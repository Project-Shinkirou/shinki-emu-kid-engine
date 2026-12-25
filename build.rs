use shinki_emu_build::{BuildAsset, CoreBuildManifest, write_core_build_manifest};
use std::path::Path;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let id = "shinki.emu.kid-engine";
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut manifest = CoreBuildManifest::new(id, "rust-cdylib")?;
    println!("cargo:rerun-if-changed=.shinki/runtime.json");
    for file in [
        "LICENSE-APACHE",
        "LICENSE-MIT",
        "LICENSE-GPL-3.0",
        "THIRD_PARTY_NOTICES.md",
        "Resources/OFL-NotoSansJP.txt",
    ] {
        println!("cargo:rerun-if-changed={file}");
        manifest.licenses.push(BuildAsset {
            source: root.join(file),
            dest: format!("licenses/{id}/{file}"),
        });
    }
    write_core_build_manifest(&manifest)?;
    Ok(())
}
