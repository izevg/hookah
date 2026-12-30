//! Round 19 live CMake regression tests: spliced/commented/digraph include alias probes (B1),
//! effective `-MF` depgen verification (B2), mixed special/ordinary Makefile2 target lists (B3),
//! and sub-second `flags.make` freshness verification without deleting user artifacts (B4).

mod b1_alias;
mod b2_b3_b4_make;
