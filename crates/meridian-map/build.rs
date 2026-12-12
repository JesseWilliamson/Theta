// Keep each vendored font part small enough for repository transfers.
use std::{env, fs::File, io, path::PathBuf};
fn main() -> io::Result<()> {
    if env::var_os("CARGO_FEATURE_LABELS").is_none() {
        return Ok(());
    }
    let mut font = File::create(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("cjk.ttc"))?;
    for i in 0..4 {
        let path = format!("assets/fonts/NotoSansCJK-Regular.ttc.{i:02}");
        println!("cargo:rerun-if-changed={path}");
        io::copy(&mut File::open(path)?, &mut font)?;
    }
    Ok(())
}
