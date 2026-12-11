//! Turns on each optional provider whose source file is in `src/`. The
//! public copy of the catalog leaves out the files of Slack and WhatsApp
//! (`.gitattributes`), and builds without them.
//!
//! The `links` key of `Cargo.toml` gives the same flags to the build script
//! of the engine (`DEP_CRONCHK_PROVIDERS_SLACK`, `…_WHATSAPP`), so that the
//! engine compiles its tests of these providers only when they are here.

use std::path::Path;

/// The providers that a copy of the catalog can leave out.
const OPTIONAL: &[&str] = &["slack", "whatsapp"];

fn main() {
    println!("cargo::rerun-if-changed=src");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for name in OPTIONAL {
        println!("cargo::rustc-check-cfg=cfg(provider_{name})");
        if src.join(format!("{name}.rs")).is_file() {
            println!("cargo::rustc-cfg=provider_{name}");
            println!("cargo::metadata={name}=1");
        }
    }
}
