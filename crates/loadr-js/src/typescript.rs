//! Turns TypeScript into JavaScript by removing the types. Nothing is checked.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use swc_common::errors::Handler;
use swc_common::sync::Lrc;
use swc_common::{SourceMap, GLOBALS};
use swc_ts_fast_strip::{operate, ErrorCode, Mode, Options, TsError};

pub fn is_typescript(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("ts" | "mts" | "cts")
    )
}

/// `source` as JavaScript if `path` names a TypeScript file.
pub fn to_javascript(source: String, path: &Path) -> Result<String, String> {
    if !is_typescript(path) {
        return Ok(source);
    }
    // Blanking types out keeps every line and column. Syntax that needs new
    // code, such as `enum`, takes the full transform, which moves lines.
    match convert(source.clone(), path, Mode::StripOnly) {
        Err(e) if matches!(e.code, ErrorCode::UnsupportedSyntax) => {
            convert(source, path, Mode::Transform)
        }
        // Types can also be imported and exported without the word `type`. The
        // full transform finds and drops those.
        Ok(stripped) => Ok(match convert(source, path, Mode::Transform) {
            Ok(full) if linked_names(&full) != linked_names(&stripped) => full,
            _ => stripped,
        }),
        result => result,
    }
    .map_err(|e| {
        format!(
            "cannot read TypeScript file {}: {}",
            path.display(),
            e.message
        )
    })
}

/// Words in the import and export lists of a module.
fn linked_names(js: &str) -> BTreeSet<&str> {
    static LISTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\b(?:import\b([^'"();]*?)\bfrom\b|export\s*\{([^}]*)\})"#)
            .expect("valid regex")
    });
    LISTS
        .captures_iter(js)
        .filter_map(|lists| lists.get(1).or(lists.get(2)))
        .flat_map(|list| {
            list.as_str()
                .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
        })
        .filter(|word| !word.is_empty())
        .collect()
}

fn convert(source: String, path: &Path, mode: Mode) -> Result<String, TsError> {
    let handler = Handler::with_emitter_writer(Box::new(std::io::sink()), None);
    let options = Options {
        filename: Some(path.display().to_string()),
        mode,
        ..Default::default()
    };
    GLOBALS.set(&Default::default(), || {
        operate(&Lrc::<SourceMap>::default(), &handler, source, options).map(|output| output.code)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_go_and_positions_stay() {
        let ts =
            "interface A { n: number }\nconst a: A = { n: 1 };\nexport default (x?: A) => a!.n;";
        let js = to_javascript(ts.into(), Path::new("a.ts")).expect("strip");
        assert!(!js.contains("interface") && !js.contains(": A"), "{js}");
        assert_eq!(js.lines().count(), 3);
        assert_eq!(js.find("a.n"), None);
        assert_eq!(js.find("const a"), ts.find("const a"));
        assert_eq!(to_javascript(ts.into(), Path::new("a.js")).expect("js"), ts);
    }

    #[test]
    fn types_can_be_imported_without_saying_so() {
        let ts = "import http, { Response } from 'loadr/http';\nimport { Options } from 'types';\n\
                  interface User { n: number }\nconst u: User = { n: 1 };\n\
                  export default (r: Response, o: Options) => http.get('/');\nexport { u, User };";
        let js = to_javascript(ts.into(), Path::new("a.ts")).expect("strip");
        for gone in ["Response", "Options", "User", "types"] {
            assert!(!js.contains(gone), "{gone}: {js}");
        }
        assert!(
            js.contains("import http from") && js.contains("export { u }"),
            "{js}"
        );
    }

    #[test]
    fn enums_are_transformed_and_errors_name_the_file() {
        let js = to_javascript("export enum E { A = 1 }".into(), Path::new("a.ts")).expect("enum");
        assert!(js.contains("E[") && !js.contains("enum"), "{js}");
        let error = to_javascript("const = ;".into(), Path::new("bad.ts")).expect_err("syntax");
        assert!(error.contains("bad.ts"), "{error}");
    }
}
