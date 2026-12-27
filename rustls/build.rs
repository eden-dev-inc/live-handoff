//! Keep the embedded library’s fixed profile separate from application flags.
//! In particular, Live Handoff logging must never enable the TLS debug log.

fn main() {
    println!("cargo:rerun-if-changed=rustls/build.rs");
    for name in [
        "bench",
        "coverage_nightly",
        "read_buf",
        "rustls_docsrs",
        "rustls_test",
    ] {
        println!("cargo:rustc-check-cfg=cfg({name})");
    }
    println!(
        r#"cargo:rustc-check-cfg=cfg(rustls_feature, values("std", "native-handoff", "aws-lc-rs", "aws_lc_rs", "brotli", "custom-provider", "fips", "hashbrown", "logging", "ring", "tls12", "zlib"))"#
    );
    if std::env::var_os("CARGO_FEATURE_TLS").is_some() {
        for feature in ["std", "native-handoff", "aws-lc-rs", "aws_lc_rs"] {
            println!(r#"cargo:rustc-cfg=rustls_feature="{feature}""#);
        }
    }
}
