//! Types and constants of ESP-WIFI-MESH, generated from the ESP-IDF 5.1.1 headers (see
//! build.rs). Only the checks below and the shared constants live here; `hn-platform` uses
//! them to keep its hand-written mirrors honest.
#![no_std]
#![allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code,
    clippy::all
)]

include!(concat!(env!("OUT_DIR"), "/idf_bindings.rs"));
