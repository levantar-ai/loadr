//! gRPC services in the files that `client.load()` names.

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use loadr_core::script::{needs_file, test_file};
use parking_lot::Mutex;
use prost_reflect::DescriptorPool;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Wanted {
    includes: Vec<String>,
    files: Vec<String>,
    sets: Vec<String>,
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
        let mut compiler = protox::Compiler::new(includes).map_err(failed)?;
        compiler
            .include_imports(true)
            .open_files(files)
            .map_err(failed)?;
        for path in compiler.files().filter_map(|file| file.path()) {
            needs_file(path);
        }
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
