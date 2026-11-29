//! Static stack depth of an Xtensa (windowed ABI) image from `objdump -d`: every function's frame is the operand of its
//! `entry a1, N`, its direct callees are the targets of `call0/4/8/12`, of a `j` into another function, and of a
//! `callx* aN` whose register was loaded from a literal that objdump names (`l32r aN, ... (4201.. <symbol>)`: the usual
//! call into flash, out of `call8` range). The deepest such chain from a root bounds what those calls can use. Calls
//! through a register loaded any other way (function pointers, `dyn` methods, the formatting machinery) are invisible
//! here; they are counted on the path and the build keeps a reserve for them. Recursion is reported, and each cycle is
//! counted once.
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Default, Clone)]
pub struct Func {
    /// Bytes `entry` allocates (0 for a function without `entry`, e.g. call0 assembly).
    pub frame: u32,
    /// Direct callees, by symbol, in order of first appearance.
    pub calls: Vec<String>,
    /// Calls through a register.
    pub indirect: u32,
}

/// The deepest direct call chain from a root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Depth {
    /// Sum of the frames along `path`.
    pub bytes: u32,
    /// (symbol, frame) from the root down.
    pub path: Vec<(String, u32)>,
    /// Calls through a register made by functions on `path` (their targets are not counted).
    pub indirect_on_path: u32,
    /// Functions reachable from the root that call back into a function above them (a cycle, counted once).
    pub recursion: BTreeSet<String>,
    /// Direct callees with no body in the image (ROM functions), counted as frame 0.
    pub unknown: BTreeSet<String>,
}

fn parse_num(v: &str) -> Option<u32> {
    let v = v.trim();
    match v.strip_prefix("0x") {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => v.parse().ok(),
    }
}

/// `<symbol>` or `<symbol+0x1c>` at the end of an instruction line.
fn target(l: &str) -> Option<&str> {
    let s = l.rfind('<')?;
    let e = l[s..].find('>')? + s;
    let t = &l[s + 1..e];
    Some(t.split('+').next().unwrap_or(t))
}

/// Every function of the disassembly.
pub fn parse(dis: &str) -> HashMap<String, Func> {
    let mut out: HashMap<String, Func> = HashMap::new();
    let mut cur: Option<String> = None;
    let mut seen_entry = false;
    // Register -> function symbol of the literal last loaded into it (cleared when the register is written otherwise).
    let mut lit: HashMap<String, String> = HashMap::new();
    for l in dis.lines() {
        if let Some(head) = l.strip_suffix(">:") {
            if let Some(i) = head.find(" <") {
                let name = head[i + 2..].to_string();
                out.entry(name.clone()).or_default();
                cur = Some(name);
                seen_entry = false;
                lit.clear();
            }
            continue;
        }
        let Some(name) = cur.as_ref() else { continue };
        // Instruction lines: "addr:\tbytes \tmnemonic\toperands".
        let mut cols = l.split('\t').map(str::trim).filter(|c| !c.is_empty());
        let (Some(addr), Some(_bytes), Some(mn)) = (cols.next(), cols.next(), cols.next()) else { continue };
        if !addr.ends_with(':') {
            continue;
        }
        let ops = cols.next().unwrap_or("");
        let f = out.get_mut(name).expect("current function exists");
        let reg = ops.split(',').next().unwrap_or("").trim();
        if mn == "l32r" {
            // "l32r\ta8, 420013ac <_stext+0x138c> (42010904 <symbol>)": the annotation names the loaded value.
            match l.rfind("> (").and_then(|i| target(&l[i + 2..])) {
                Some(t) if !t.contains('+') => lit.insert(reg.to_string(), t.to_string()),
                _ => lit.remove(reg),
            };
            continue;
        }
        let writes_first = !(mn.starts_with('s') && !mn.starts_with("sub") && !mn.starts_with("sext") && !mn.starts_with("sll") && !mn.starts_with("sra") && !mn.starts_with("srl") && !mn.starts_with("src") && !mn.starts_with("sel"))
            && !mn.starts_with('b')
            && !mn.starts_with("call")
            && !mn.starts_with("ret")
            && !mn.starts_with("wsr")
            && !mn.starts_with("wur");
        match mn {
            "entry" if !seen_entry => {
                seen_entry = true;
                f.frame = ops.split(',').nth(1).and_then(parse_num).unwrap_or(0);
            }
            "call0" | "call4" | "call8" | "call12" | "j" => {
                if let Some(t) = target(l) {
                    if t != name && (mn != "j" || !t.starts_with('.')) && !f.calls.iter().any(|c| c == t) {
                        f.calls.push(t.to_string());
                    }
                }
            }
            "callx0" | "callx4" | "callx8" | "callx12" => match lit.get(reg) {
                Some(t) if t != name => {
                    if !f.calls.iter().any(|c| c == t) {
                        f.calls.push(t.clone());
                    }
                }
                _ => f.indirect += 1,
            },
            _ => {
                if writes_first {
                    lit.remove(reg);
                }
            }
        }
    }
    // A `j` to a label inside the same function is a branch, not a call: keep only targets that are functions.
    let names: BTreeSet<String> = out.keys().cloned().collect();
    for f in out.values_mut() {
        f.calls.retain(|c| names.contains(c) || !c.starts_with('.'));
    }
    out
}

/// The deepest direct call chain from `root`, or `None` when the root is not in the image.
pub fn deepest(funcs: &HashMap<String, Func>, root: &str) -> Option<Depth> {
    deepest_cut(funcs, root, |_| false)
}

/// Like [`deepest`], with the functions for which `leaf` is true counted by their own frame only (their callees are not
/// followed).
pub fn deepest_cut(funcs: &HashMap<String, Func>, root: &str, leaf: impl Fn(&str) -> bool) -> Option<Depth> {
    funcs.get(root)?;
    let mut memo: HashMap<String, (u32, Option<String>)> = HashMap::new();
    let mut on_path: BTreeSet<String> = BTreeSet::new();
    let mut recursion = BTreeSet::new();
    let mut unknown = BTreeSet::new();
    // Iterative depth-first search (the graph of a big image is deeper than a host thread's stack likes).
    enum Step {
        Enter(String),
        Leave(String),
    }
    let mut work = vec![Step::Enter(root.to_string())];
    while let Some(s) = work.pop() {
        match s {
            Step::Enter(n) => {
                if memo.contains_key(&n) || on_path.contains(&n) {
                    continue;
                }
                on_path.insert(n.clone());
                work.push(Step::Leave(n.clone()));
                let calls: &[String] = if leaf(&n) { &[] } else { &funcs[&n].calls };
                for c in calls {
                    if !funcs.contains_key(c) {
                        unknown.insert(c.clone());
                    } else if on_path.contains(c) {
                        recursion.insert(c.clone());
                    } else if !memo.contains_key(c) {
                        work.push(Step::Enter(c.clone()));
                    }
                }
            }
            Step::Leave(n) => {
                let f = &funcs[&n];
                let mut best: (u32, Option<String>) = (0, None);
                let calls: &[String] = if leaf(&n) { &[] } else { &f.calls };
                for c in calls {
                    if let Some(&(d, _)) = memo.get(c) {
                        if d > best.0 {
                            best = (d, Some(c.clone()));
                        }
                    }
                }
                memo.insert(n.clone(), (f.frame + best.0, best.1));
                on_path.remove(&n);
            }
        }
    }
    let mut path = Vec::new();
    let mut indirect_on_path = 0;
    let mut n = Some(root.to_string());
    while let Some(s) = n {
        let f = &funcs[&s];
        indirect_on_path += f.indirect;
        path.push((s.clone(), f.frame));
        n = memo.get(&s).and_then(|(_, c)| c.clone());
    }
    Some(Depth { bytes: memo[root].0, path, indirect_on_path, recursion, unknown })
}

/// The 802.11ah vendor library (closed source): its functions run mostly in the vendor's own tasks, and its static call
/// graph joins paths of different tasks (from `mmwlan_boot` the chain through the supplicant reaches 13 KB, which no task
/// runs). On the main task it is entered at boot (`link::up`) and for counters; the boot low-water is MEASURED instead
/// (`diag: main task stack never used so far`) and each vendor function counts with its own frame only.
pub fn is_vendor(sym: &str) -> bool {
    ["mmint_", "mmwlan_", "mmhal_", "mmdrv_", "mmosal_", "mmpkt", "mmipal_", "mmutils_"].iter().any(|p| sym.starts_with(p))
}

/// Free main task stack the build requires at the deepest static chain (the relay's target at its MEASURED low-water,
/// docs/E2E-CHAIN-RUNBOOK.md "main task stack").
pub const MAIN_STACK_FREE_TARGET: u32 = 6 * 1024;

/// The build-time check of the main task: the deepest direct chain from `main_task` (or `app_main`), vendor functions
/// counted by their own frame, must leave [`MAIN_STACK_FREE_TARGET`] of `stack` free. `Ok` and `Err` both carry the report.
pub fn check_main_stack(funcs: &HashMap<String, Func>, stack: u32) -> Result<String, String> {
    let root = if funcs.contains_key("main_task") { "main_task" } else { "app_main" };
    let d = deepest_cut(funcs, root, is_vendor).ok_or_else(|| "stack check: neither main_task nor app_main in the ELF".to_string())?;
    let run = funcs.iter().filter(|(k, _)| is_app_run(k)).map(|(_, f)| f.frame).max();
    let mut r = format!(
        "stack check: deepest direct chain from {root} {} bytes of the {stack} byte main task stack, {} free (target {}); run() frame {}; {} calls through a register on the chain are not counted\n",
        d.bytes,
        stack as i64 - i64::from(d.bytes),
        MAIN_STACK_FREE_TARGET,
        run.map_or("inlined into app_main".to_string(), |f| format!("{f} bytes")),
        d.indirect_on_path
    );
    let mut sum = 0;
    for (n, f) in &d.path {
        sum += f;
        r.push_str(&format!("  {f:>6} {sum:>7}  {}\n", readable(n)));
    }
    if d.bytes + MAIN_STACK_FREE_TARGET > stack {
        Err(r)
    } else {
        Ok(r)
    }
}

/// Functions whose symbol is `<crate>::app::run` (the node apps' main loop) in either Rust mangling: v0 ends with
/// `3app3run`, legacy is `_ZN...3app3run17h<16 hex>E`. A closure or a generic instantiated with one of run's closures
/// (whose symbol contains `3app3run` in the middle) does not match.
pub fn is_app_run(sym: &str) -> bool {
    if sym.starts_with("_R") {
        return sym.ends_with("3app3run");
    }
    if let Some(body) = sym.strip_prefix("_ZN").and_then(|s| s.strip_suffix('E')) {
        if let Some(i) = body.rfind("17h") {
            let (head, hash) = (&body[..i], &body[i + 3..]);
            return hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && head.ends_with("3app3run");
        }
    }
    false
}

/// A readable name (Rust symbols demangled without the hash; anything else unchanged).
pub fn readable(sym: &str) -> String {
    format!("{:#}", rustc_demangle::demangle(sym))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIS: &str = "\
42000000 <app_main>:
42000000:\t004136 \tentry\ta1, 32
42000003:\tb27d81 \tl32r\ta8, 420013ac <_stext+0x138c> (42000100 <_RNvNtCs1_8hn_relay3app3run>)
42000006:\t0008e0 \tcallx8\ta8
42000009:\tb27d91 \tl32r\ta9, 420013b0 <_stext+0x1390> (42000300 <report>)
4200000c:\t0a0c   \tmovi.n\ta9, 0
4200000e:\t0009e0 \tcallx8\ta9
42000100 <_RNvNtCs1_8hn_relay3app3run>:
42000100:\t446136 \tentry\ta1, 0x1e40
42000103:\t000065 \tcall8\t42000200 <_RNvNtCs1_8hn_relay3app11camera_tick>
42000106:\t000065 \tcall8\t42000300 <report>
42000109:\t0008e0 \tcallx8\ta8
4200010c:\t000065 \tcall8\t40001234 <memcpy>
4200010f:\tfffe06 \tj\t42000112 <_RNvNtCs1_8hn_relay3app3run+0x12>
42000200 <_RNvNtCs1_8hn_relay3app11camera_tick>:
42000200:\t006136 \tentry\ta1, 0x300
42000203:\t000065 \tcall8\t42000400 <seal>
42000300 <report>:
42000300:\t006136 \tentry\ta1, 0x500
42000400 <seal>:
42000400:\t006136 \tentry\ta1, 0x200
42000403:\t000065 \tcall8\t42000500 <derive>
42000500 <derive>:
42000500:\t006136 \tentry\ta1, 0x5a0
42000503:\t000065 \tcall8\t42000400 <seal>
42000600 <_RINvMs0_Cs9_7moq_fecNtB6_7Encoder11close_blockNCNvNtCs1_8hn_relay3app3runs3_0E0EB27_>:
42000600:\t006136 \tentry\ta1, 48
";

    #[test]
    fn deepest_chain_sums_frames_along_direct_calls() {
        let f = parse(DIS);
        assert_eq!(f["app_main"].frame, 32);
        // a literal-loaded call is direct; one whose register was overwritten after the load is not
        assert_eq!((f["app_main"].calls.clone(), f["app_main"].indirect), (vec!["_RNvNtCs1_8hn_relay3app3run".to_string()], 1));
        assert_eq!(f["_RNvNtCs1_8hn_relay3app3run"].frame, 0x1e40);
        assert_eq!(f["_RNvNtCs1_8hn_relay3app3run"].indirect, 1);
        // the j to a label inside run is a branch, not a call
        assert!(!f["_RNvNtCs1_8hn_relay3app3run"].calls.iter().any(|c| c.contains("run+")));
        let d = deepest(&f, "app_main").unwrap();
        // app_main 32 + run 7744 + camera_tick 768 + seal 512 + derive 1440 = 10496 (report is shallower: 7744 + 1280)
        assert_eq!(d.bytes, 32 + 0x1e40 + 0x300 + 0x200 + 0x5a0);
        let names: Vec<&str> = d.path.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["app_main", "_RNvNtCs1_8hn_relay3app3run", "_RNvNtCs1_8hn_relay3app11camera_tick", "seal", "derive"]);
        assert_eq!(d.indirect_on_path, 2);
        assert!(d.recursion.contains("seal"), "derive calls seal again: {:?}", d.recursion);
        assert!(d.unknown.contains("memcpy"));
        assert!(deepest(&f, "nothing").is_none());
        let d = deepest(&f, "report").unwrap();
        assert_eq!((d.bytes, d.path.len()), (0x500, 1));
    }

    #[test]
    fn main_stack_check_cuts_vendor_graphs_and_wants_the_target_free() {
        let dis = "\
40000000 <main_task>:
40000000:\t004136 \tentry\ta1, 48
40000003:\t000065 \tcall8\t42000000 <app_main>
42000000 <app_main>:
42000000:\t004136 \tentry\ta1, 64
42000003:\t000065 \tcall8\t42000100 <mmwlan_boot>
42000006:\t000065 \tcall8\t42000300 <loop>
42000100 <mmwlan_boot>:
42000100:\t004136 \tentry\ta1, 128
42000103:\t000065 \tcall8\t42000200 <mmint_deep>
42000200 <mmint_deep>:
42000200:\t004136 \tentry\ta1, 0x4000
42000300 <loop>:
42000300:\t004136 \tentry\ta1, 0x1000
";
        let f = parse(dis);
        // without the cut the vendor chain (16 KB) decides; with it the app's loop does: 48 + 64 + 4096 = 4208
        assert_eq!(deepest(&f, "main_task").unwrap().bytes, 48 + 64 + 128 + 0x4000);
        let ok = check_main_stack(&f, 16384).unwrap();
        assert!(ok.contains("4208 bytes") && ok.contains("12176 free"), "{ok}");
        let err = check_main_stack(&f, 4208 + MAIN_STACK_FREE_TARGET - 1).unwrap_err();
        assert!(err.contains("loop"), "{err}");
        assert!(check_main_stack(&f, 4208 + MAIN_STACK_FREE_TARGET).is_ok());
    }

    #[test]
    fn app_run_is_matched_exactly_in_both_manglings() {
        assert!(is_app_run("_RNvNtCs1_8hn_relay3app3run"));
        assert!(is_app_run("_ZN8hn_relay3app3run17h0123456789abcdefE"));
        // the generic instantiated with a closure of run (the symbol the first version of the check took for run)
        assert!(!is_app_run("_RINvMs0_Cs9_7moq_fecNtB6_7Encoder11close_blockNCNvNtCs1_8hn_relay3app3runs3_0E0EB27_"));
        assert!(!is_app_run("_RNCNvNtCs1_8hn_relay3app3run0B5_"));
        assert!(!is_app_run("_ZN8hn_relay3app3run28_$u7b$$u7b$closure$u7d$$u7d$17h0123456789abcdefE"));
        assert!(!is_app_run("_ZN8hn_relay3app3run17h0123E"));
        assert!(!is_app_run("_RNvNtCs1_8hn_relay3app7run_one"));
        assert!(!is_app_run("app_main"));
        let f = parse(DIS);
        let runs: Vec<&String> = f.keys().filter(|k| is_app_run(k)).collect();
        assert_eq!(runs, [&"_RNvNtCs1_8hn_relay3app3run".to_string()]);
    }

    #[test]
    fn readable_names() {
        assert_eq!(readable("_RNvNtCs2hEFQB7lSja_8hn_relay3app3run"), "hn_relay::app::run");
        assert_eq!(readable("_ZN8hn_relay3app3run17h0123456789abcdefE"), "hn_relay::app::run");
        assert_eq!(readable("xQueueSemaphoreTake"), "xQueueSemaphoreTake");
    }
}
