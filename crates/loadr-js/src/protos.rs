//! gRPC services in the files that `client.load()` names.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use loadr_core::script::{may_read, needs_file, test_file, OUTSIDE};
use parking_lot::Mutex;
use prost_reflect::DescriptorPool;
use protox::file::{File, FileResolver, GoogleFileResolver, IncludeFileResolver};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Wanted {
    includes: Vec<String>,
    files: Vec<String>,
    sets: Vec<String>,
}

/// Finds files and what they import below `includes`, but none that scripts may not read.
struct Confined {
    base: PathBuf,
    includes: Vec<PathBuf>,
}

impl FileResolver for Confined {
    fn resolve_path(&self, path: &Path) -> Option<String> {
        let mut dirs = self.includes.iter();
        dirs.find_map(|dir| IncludeFileResolver::new(dir.clone()).resolve_path(path))
    }

    fn open_file(&self, name: &str) -> Result<File, protox::Error> {
        for path in self.includes.iter().map(|dir| dir.join(name)) {
            let Ok(real) = path.canonicalize() else {
                continue;
            };
            if !real.starts_with(&self.base) && !may_read(&real) {
                return Err(protox::Error::new(format!("{name}: {OUTSIDE}")));
            }
            needs_file(&path);
            return File::open(name, &real);
        }
        // Those that come with every protobuf compiler.
        GoogleFileResolver::new().open_file(name)
    }
}

/// Every VU asks for the same.
static KNOWN: LazyLock<Mutex<HashMap<String, Value>>> = LazyLock::new(Mutex::default);

/// The methods in the files that `wanted`, a [`Wanted`] as JSON, names.
pub fn methods(base_dir: &Path, wanted: &str) -> Result<Value, String> {
    let key = format!("{}\n{wanted}", base_dir.display());
    let mut known = KNOWN.lock();
    if let Some(methods) = known.get(&key) {
        return Ok(methods.clone());
    }
    let wanted: Wanted = serde_json::from_str(wanted).map_err(|e| e.to_string())?;
    let file =
        |path: &String| test_file(base_dir, path).map_err(|e| format!("cannot load {path}: {e}"));
    let mut pool = DescriptorPool::new();
    if !wanted.files.is_empty() {
        let mut files = Vec::new();
        let mut includes = Vec::new();
        for path in &wanted.includes {
            includes.push(file(path)?);
        }
        for path in &wanted.files {
            // Named relative to one of the include directories, or to the test.
            let named = wanted.includes.iter().map(|dir| format!("{dir}/{path}"));
            let found = named
                .filter_map(|path| test_file(base_dir, &path).ok())
                .next();
            let found = found.map_or_else(|| file(path), Ok)?;
            includes.extend(found.parent().map(Path::to_path_buf));
            files.push(found);
        }
        let failed = |e: protox::Error| format!("cannot load {}: {e}", wanted.files.join(", "));
        let base = base_dir.canonicalize().map_err(|e| e.to_string())?;
        let mut compiler = protox::Compiler::with_file_resolver(Confined { base, includes });
        compiler
            .include_imports(true)
            .open_files(files)
            .map_err(failed)?;
        pool = compiler.descriptor_pool();
    }
    for path in &wanted.sets {
        let set = std::fs::read(file(path)?).map_err(|e| format!("cannot load {path}: {e}"))?;
        pool.decode_file_descriptor_set(set.as_slice())
            .map_err(|e| format!("{path} is not a descriptor set: {e}"))?;
    }
    let mut methods = Vec::new();
    for method in pool
        .services()
        .flat_map(|service| service.methods().collect::<Vec<_>>())
    {
        let service = method.parent_service();
        methods.push(json!({
            "package": service.package_name(),
            "service": service.name(),
            "full_method": format!("/{}/{}", service.full_name(), method.name()),
            "name": method.name(),
            "is_client_stream": method.is_client_streaming(),
            "is_server_stream": method.is_server_streaming(),
        }));
    }
    known.insert(key, methods.clone().into());
    Ok(methods.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_stay_where_scripts_may_read() {
        let dir = tempfile::tempdir().expect("dir");
        let base = dir.path().join("test");
        std::fs::create_dir_all(base.join("protos")).expect("mkdir");
        let write = |path: &str, text: &str| {
            std::fs::write(dir.path().join(path), format!("syntax = \"proto3\";{text}"))
                .expect("write");
        };
        write("outside.proto", "message Out {}");
        write(
            "test/protos/b.proto",
            "import \"google/protobuf/empty.proto\";",
        );
        write(
            "test/protos/good.proto",
            "import \"b.proto\"; message A {} service S { rpc Do(A) returns (A); }",
        );
        write("test/protos/bad.proto", "import \"../../outside.proto\";");
        write(
            "test/protos/worse.proto",
            &format!("import \"{}/outside.proto\";", dir.path().display()),
        );
        let load = |file: &str| {
            let wanted = json!({ "includes": ["protos"], "files": [file], "sets": [] });
            methods(&base, &wanted.to_string())
        };
        assert_eq!(load("good.proto").expect("good")[0]["full_method"], "/S/Do");
        // The parser refuses such names itself.
        assert!(load("bad.proto").is_err() && load("worse.proto").is_err());
        #[cfg(unix)]
        {
            let link = base.join("protos/link.proto");
            std::os::unix::fs::symlink(dir.path().join("outside.proto"), link).expect("link");
            write("test/protos/linked.proto", "import \"link.proto\";");
            let error = load("linked.proto").expect_err("link");
            assert!(error.contains("outside the test directory"), "{error}");
        }
    }
}
