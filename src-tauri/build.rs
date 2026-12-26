fn main() {
    check_java_url();
    check_public_key();
    tauri_build::build()
}

/// The Java server address is baked into the binary, so fail the build early if it is wrong.
/// Several addresses (mirrors) can be separated by spaces or commas.
fn check_java_url() {
    println!("cargo:rerun-if-env-changed=PRESTARTER_JAVA_URL");
    println!("cargo:rerun-if-env-changed=PRESTARTER_ALLOW_HTTP");

    let value = std::env::var("PRESTARTER_JAVA_URL").unwrap_or_default();
    let allow_http = std::env::var("PRESTARTER_ALLOW_HTTP").is_ok_and(|v| v == "1");
    let urls: Vec<_> = value
        .split([' ', ',', '\n'])
        .map(|url| url.trim().trim_end_matches('/'))
        .filter(|url| !url.is_empty())
        .collect();

    let allowed = |url: &&str| url.starts_with("https://") || (allow_http && url.starts_with("http://"));
    if urls.is_empty() || !urls.iter().all(allowed) {
        panic!(
            "Set PRESTARTER_JAVA_URL to the Java folder on your server, e.g. https://launcher.example.com/java27 \
             (plain http:// additionally requires PRESTARTER_ALLOW_HTTP=1)"
        );
    }
    println!("cargo:rustc-env=PRESTARTER_JAVA_URL={}", urls.join(" "));
    println!(
        "cargo:rustc-env=PRESTARTER_ALLOW_HTTP={}",
        if allow_http { "1" } else { "0" }
    );
}

/// Optional Ed25519 key: when set, only Java manifests signed with it are accepted.
fn check_public_key() {
    println!("cargo:rerun-if-env-changed=PRESTARTER_PUBLIC_KEY");

    let key = std::env::var("PRESTARTER_PUBLIC_KEY").unwrap_or_default();
    let key = key.trim();
    if !key.is_empty() && (key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit())) {
        panic!("PRESTARTER_PUBLIC_KEY must be 64 hex characters, as printed by scripts/sign-java.py");
    }
    println!("cargo:rustc-env=PRESTARTER_PUBLIC_KEY={key}");
}
