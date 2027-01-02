//! Links `librocaos.a`: the one in `$ROCAOS_LIB_DIR`, or one built here from `../../src` with
//! `nim` (`$NIM` overrides the compiler). A prebuilt library must use the same Nim flags.

use std::{env, path::PathBuf, process::Command};

fn main() {
    let repo = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    println!("cargo:rerun-if-env-changed=ROCAOS_LIB_DIR");
    println!("cargo:rerun-if-env-changed=NIM");
    println!("cargo:rerun-if-changed={}", repo.join("src").display());
    println!("cargo:rerun-if-changed={}", repo.join("include/rocaos.h").display());

    let lib_dir = match env::var_os("ROCAOS_LIB_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
            let status = Command::new(env::var_os("NIM").unwrap_or_else(|| "nim".into()))
                .args(["c", "--parallelBuild:2", "--app:staticLib", "--noMain"])
                .args(["--mm:atomicArc", "--threads:on", "-d:useMalloc", "-d:release"])
                .args(["--passC:-fPIC", "--hints:off"])
                .arg(format!("--nimcache:{}", out.join("nimcache").display()))
                .arg(format!("-o:{}", out.join("librocaos.a").display()))
                .arg(repo.join("src/rocaos_c_api.nim"))
                .status()
                .expect("cannot run nim; install it or set ROCAOS_LIB_DIR");
            assert!(status.success(), "nim failed to build librocaos.a");
            out
        }
    };
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static=rocaos");
    println!("cargo:rustc-link-lib=m");
    println!("cargo:rustc-link-lib=pthread");
}
