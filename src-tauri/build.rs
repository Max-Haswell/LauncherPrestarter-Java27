fn main() {
    check_java_url();
    tauri_build::build()
}

/// The Java server address is baked into the binary, so fail the build early if it is wrong.
fn check_java_url() {
    println!("cargo:rerun-if-env-changed=PRESTARTER_JAVA_URL");
    println!("cargo:rerun-if-env-changed=PRESTARTER_ALLOW_HTTP");

    let url = std::env::var("PRESTARTER_JAVA_URL").unwrap_or_default();
    let allow_http = std::env::var("PRESTARTER_ALLOW_HTTP").is_ok_and(|v| v == "1");

    if url.starts_with("https://") || (allow_http && url.starts_with("http://")) {
        println!("cargo:rustc-env=PRESTARTER_JAVA_URL={}", url.trim_end_matches('/'));
    } else {
        panic!(
            "Set PRESTARTER_JAVA_URL to the Java folder on your server, e.g. https://launcher.example.com/java27 \
             (plain http:// additionally requires PRESTARTER_ALLOW_HTTP=1)"
        );
    }
}
