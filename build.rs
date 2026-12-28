//! Met l'app web (`src/server/web/app`, construite par `mobile/tool/build-web.sh`) dans le serveur :
//! chaque fichier compressé, avec son type et son empreinte. Absente, ou d'une autre version : le
//! serveur se compile sans elle, et `/app/` le dit (`HOMESMART_WEB_APP=required`, dans les releases :
//! la compilation échoue).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "server")]
    web_app::embed();
}

#[cfg(feature = "server")]
mod web_app {
    use std::fmt::Write as _;
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::io::Write as _;
    use std::path::{Path, PathBuf};

    const FROM: &str = "src/server/web/app";

    pub fn embed() {
        println!("cargo:rerun-if-changed={FROM}");
        println!("cargo:rerun-if-env-changed=HOMESMART_WEB_APP");
        let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
        let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR")).join(FROM);
        let mut files = Vec::new();
        if ready(&root) {
            list(&root, &root, &mut files);
        }
        let required = std::env::var("HOMESMART_WEB_APP").is_ok_and(|v| v == "required");
        assert!(!required || files.iter().any(|(served, _)| served == "main.dart.js"), "app web absente de {FROM}, ou d'une autre version : lance mobile/tool/build-web.sh");
        files.sort();
        let mut table = String::from("pub static FILES: &[File] = &[\n");
        for (i, (served, path)) in files.iter().enumerate() {
            let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{} : {e}", path.display()));
            let mut h = DefaultHasher::new();
            bytes.hash(&mut h);
            let packed = out.join(format!("web-{i}.gz"));
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
            gz.write_all(&bytes).and_then(|()| gz.finish()).and_then(|b| std::fs::write(&packed, b)).unwrap_or_else(|e| panic!("{} : {e}", packed.display()));
            let etag = format!("\"{:016x}\"", h.finish());
            writeln!(table, "    File {{ path: {served:?}, mime: {:?}, etag: {etag:?}, gz: include_bytes!({:?}) }},", mime(served), packed.display().to_string()).expect("texte");
        }
        table.push_str("];\n");
        std::fs::write(out.join("web_app.rs"), table).expect("écriture de web_app.rs");
    }

    /// L'app est là, et de la même version que le serveur.
    fn ready(root: &Path) -> bool {
        let Ok(said) = std::fs::read_to_string(root.join("version.json")) else { return false };
        let ours = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
        let same = said.contains(&format!("\"version\":\"{ours}\""));
        if !same {
            println!("cargo:warning=app web d'une autre version que le serveur ({ours}) : laissée de côté ; relance mobile/tool/build-web.sh");
        }
        same
    }

    fn list(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
        for e in std::fs::read_dir(dir).expect("dossier de l'app web").flatten() {
            let p = e.path();
            if p.is_dir() {
                list(root, &p, out);
            } else if p.file_name().is_some_and(|n| n != "README.md") {
                let served = p.strip_prefix(root).expect("sous-dossier").to_string_lossy().replace('\\', "/");
                out.push((served, p));
            }
        }
    }

    fn mime(path: &str) -> &'static str {
        match path.rsplit('.').next().unwrap_or("") {
            "html" => "text/html; charset=utf-8",
            "js" => "text/javascript; charset=utf-8",
            "css" => "text/css; charset=utf-8",
            "json" => "application/json",
            "wasm" => "application/wasm",
            "png" => "image/png",
            "ttf" => "font/ttf",
            "otf" => "font/otf",
            _ => "application/octet-stream",
        }
    }
}
