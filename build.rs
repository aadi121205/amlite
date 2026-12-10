use std::{env, path::PathBuf, process::Command};

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let ui_out = out.join("ui");
    std::fs::create_dir_all(&ui_out).unwrap();
    let blps: Vec<PathBuf> = std::fs::read_dir("data/ui")
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "blp"))
        .collect();
    for p in &blps {
        println!("cargo:rerun-if-changed={}", p.display());
    }
    let status = Command::new("blueprint-compiler")
        .arg("batch-compile")
        .arg(&ui_out)
        .arg("data/ui")
        .args(&blps)
        .status()
        .expect("blueprint-compiler not found (apt install blueprint-compiler)");
    assert!(status.success(), "blueprint-compiler failed");
    println!("cargo:rerun-if-changed=data/amlite.gresource.xml");
    println!("cargo:rerun-if-changed=data/style.css");
    println!("cargo:rerun-if-changed=data/style-dark.css");
    glib_build_tools::compile_resources(
        &[ui_out.to_str().unwrap(), "data"],
        "data/amlite.gresource.xml",
        "amlite.gresource",
    );
}
