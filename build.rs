use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=packaging/MixWire.ico");
    println!("cargo:rerun-if-changed=packaging/windows.rc");
    println!("cargo:rerun-if-env-changed=MIXWIRE_RC");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let rc = env::var_os("MIXWIRE_RC").unwrap_or_else(|| "llvm-rc".into());
    let res = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("mixwire.res");
    match Command::new(rc)
        .args(["/no-preprocess", "/fo"])
        .arg(&res)
        .arg("packaging/windows.rc")
        .status()
    {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg-bin=mixwire={}", res.display())
        }
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound && env::var_os("MIXWIRE_RC").is_none() =>
        {
            println!("cargo:warning=Install llvm-rc for the Windows executable icon")
        }
        result => panic!("Failed to compile Windows resources: {result:?}"),
    }
}
