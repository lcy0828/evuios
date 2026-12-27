//! `cargo run -p evuios-api --example generate`: refresh the files derived from the method list.

fn main() -> std::io::Result<()> {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    for (path, text) in [
        ("sdk/web/src/api.gen.ts", evuios_api::generate::typescript()),
        ("docs/API.md", evuios_api::generate::markdown()),
    ] {
        let path = format!("{root}/{path}");
        std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap())?;
        std::fs::write(&path, text)?;
        println!("{path}");
    }
    Ok(())
}
