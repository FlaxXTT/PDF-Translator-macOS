use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn main() -> io::Result<()> {
    let root = PathBuf::from("zotero-plugin");
    let output = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let mut archive = ZipWriter::new(File::create(output.join("pdf-translator-zotero.xpi"))?);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for name in [
        "manifest.json",
        "bootstrap.js",
        "content/core.js",
        "content/library-collections.sql",
        "content/library-items.sql",
        "content/icons/icon.svg",
    ] {
        let path = root.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        archive.start_file(name, options)?;
        archive.write_all(&fs::read(path)?)?;
    }
    archive.finish()?;
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=packaging/windows/pdf-translator.rc");
        println!("cargo:rerun-if-changed=packaging/windows/AppIcon.ico");
        println!("cargo:rerun-if-changed=packaging/windows/pdf-translator.manifest");
        embed_resource::compile("packaging/windows/pdf-translator.rc", embed_resource::NONE)
            .manifest_required()
            .expect("Could not compile Windows application resources");
    }
    Ok(())
}
