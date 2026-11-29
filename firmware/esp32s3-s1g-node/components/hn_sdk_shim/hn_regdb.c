/*
 * Accessor for the SDK's regulatory table, used by the bindgen link path (hn-sdk-bindgen).
 * mmwlan_regdb.def defines its table as static data in a header, which no binding can reach, so
 * this translation unit includes it and returns the pointer. No logic. Compiled instead of
 * hn_s1g_link.c when HN_LINK_IMPL=rust.
 */
#include "mmwlan_regdb.def"

const struct mmwlan_regulatory_db *hn_regulatory_db(void)
{
    return get_regulatory_db();
}
