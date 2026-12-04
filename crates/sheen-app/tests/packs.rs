//! Machine-check every example pack under `packs/`.
//!
//! The cookbook and the example packs are documentation: if one drifts from the
//! manifest/shader contract, this test fails, so the docs cannot rot silently.
//! It needs no GPU (manifest load + shader compile only), so it runs everywhere.

use std::path::Path;

use sheen_core::Effect;

#[test]
fn every_pack_on_disk_validates_and_compiles() {
    let packs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
    let entries = std::fs::read_dir(&packs)
        .unwrap_or_else(|err| panic!("cannot read {}: {err}", packs.display()));

    let mut count = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let effect = Effect::from_dir(&path)
            .unwrap_or_else(|err| panic!("{} is not a valid pack: {err}", path.display()));
        sheen_gpu::shader::inspect(&effect.shader)
            .unwrap_or_else(|err| panic!("{} shader does not compile: {err}", path.display()));
        count += 1;
    }

    assert!(
        count >= 5,
        "expected at least the five builtin packs, found {count} in {}",
        packs.display()
    );
}
