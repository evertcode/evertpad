//! On Windows, puts the icon inside the program.

fn main() {
    println!("cargo::rerun-if-changed=assets/evertpad.rc");
    println!("cargo::rerun-if-changed=assets/evertpad.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("assets/evertpad.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("cannot add the icon to the program");
    }
}
