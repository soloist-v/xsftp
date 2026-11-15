fn main() {
    println!("cargo:rerun-if-changed=assets/icon.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    let native = std::env::var_os("CARGO_FEATURE_NATIVE").is_some();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && std::env::var_os("CARGO_FEATURE_LEGACY").is_some()
        && !native
    {
        // Allow an older bundled libxdo beside optional legacy builds.
        // Resolve from its location so launching from another directory works.
        println!("cargo:rustc-link-arg-bin=xsftp=-Wl,-rpath,$ORIGIN/lib");
    }

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let notice = native.then(|| {
            let path = "../../LICENSES/syntax-highlighting.txt";
            println!("cargo:rerun-if-changed={path}");
            let manifest = env!("CARGO_MANIFEST_DIR").replace('\\', "/");
            format!("XSFTP_SYNTAX_NOTICE={:?}", format!("{manifest}/{path}"))
        });
        let macros = embed_resource::ParamsMacros(notice);
        embed_resource::compile_for("assets/icon.rc", ["xsftp"], macros)
            .manifest_required()
            .expect("failed to embed the Windows application resources");
    }
}
