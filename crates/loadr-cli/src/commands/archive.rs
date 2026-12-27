//! `loadr archive`, `deps` and `inspect`: a test in one file with all it needs, what
//! that is, and what the test asks for.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use anyhow::Context as _;
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::commands::controller::collect_files;
use crate::commands::run::{load_script, TestArgs};
use crate::script_test::{self, ScriptTest};

/// Describes the test in an archive, next to the directory [`FILES`].
const ABOUT: &str = "loadr.json";
const FILES: &str = "files";

#[derive(Serialize, Deserialize)]
struct About {
    /// The version that wrote it.
    loadr: String,
    /// The test's path in [`FILES`].
    test: String,
    /// What `-e` said.
    env: Vec<String>,
    no_system_env: bool,
    #[serde(flatten)]
    layers: Layers,
    /// Modules from the web, by URL.
    modules: HashMap<String, String>,
}

/// Options for the script, from the command line that wrote an archive.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Layers {
    pub below: Map<String, Value>,
    pub above: Map<String, Value>,
}

#[derive(Args)]
pub struct ArchiveArgs {
    #[command(flatten)]
    source: TestArgs,
    /// Where to write it
    #[arg(short = 'O', long, value_name = "PATH", default_value = "archive.tar")]
    output: PathBuf,
}

#[derive(Args)]
pub struct DepsArgs {
    #[command(flatten)]
    source: TestArgs,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct InspectArgs {
    #[command(flatten)]
    source: TestArgs,
    /// Add how long the test runs at most, and how many users it needs at once
    #[arg(long)]
    execution_requirements: bool,
}

/// A test that has been read, with the files that this took.
struct Opened {
    plan: loadr_config::TestPlan,
    /// What a script exports, with the flags; empty for YAML.
    options: Map<String, Value>,
    files: BTreeSet<PathBuf>,
}

fn open(args: &TestArgs) -> anyhow::Result<Opened> {
    let opts = args.prepare()?;
    let path = &args.test;
    let opened = |plan, options| Opened {
        plan,
        options,
        files: loadr_core::script::needed_files(),
    };
    if script_test::is_script(path) {
        let ScriptTest {
            loaded, options, ..
        } = load_script(args, &opts)?;
        return Ok(opened(loaded.plan, options));
    }
    anyhow::ensure!(
        args.load.is_empty()? && args.config.is_none(),
        "{} is not a script: give flags that change the load when it runs",
        path.display()
    );
    let loaded = loadr_config::load_file(path, &opts)?;
    let base = loaded.base_dir.canonicalize()?;
    if let Some(js) = &loaded.plan.js {
        // Reads what the script opens.
        loadr_js::JsEngine::new(js, &base).map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    let named = collect_files(&loaded.plan, std::slice::from_ref(&base));
    let mut opened = opened(loaded.plan, Map::new());
    opened.files.insert(path.canonicalize()?);
    let named = named.map_err(anyhow::Error::msg)?.into_keys();
    opened.files.extend(named.map(|name| base.join(name)));
    Ok(opened)
}

pub fn archive(args: ArchiveArgs) -> anyhow::Result<i32> {
    let source = &args.source;
    anyhow::ensure!(!is_archive(&source.test), "this is an archive already");
    anyhow::ensure!(
        source.load.scenario.is_empty(),
        "give --scenario when the archive runs"
    );
    let test = open(source)?;
    for (name, secret) in &test.plan.secrets {
        if let Some(file) = &secret.file {
            tracing::warn!("secret `{name}` is not in the archive: {}", file.display());
        }
    }
    let below = source.config()?;
    let keys = below.get("tlsAuth").is_some();
    let named = source
        .env
        .iter()
        .map(|given| given.split('=').next().unwrap_or(given));
    let named: Vec<&str> = named.chain(keys.then_some("tlsAuth")).collect();
    if !named.is_empty() {
        tracing::warn!("the archive has the values of {} in it", named.join(", "));
    }
    let about = About {
        loadr: env!("CARGO_PKG_VERSION").to_string(),
        test: String::new(),
        env: source.env.clone(),
        no_system_env: source.no_system_env,
        layers: Layers {
            below,
            above: source.above()?,
        },
        modules: loadr_js::fetched(),
    };
    let packed = pack(about, &source.test, &test.files)?;

    // Links between packages, for one, get lost.
    let copy = unpack(&packed)?;
    if script_test::is_script(&copy.args.test) {
        loadr_core::script::allow_reads(&[copy.files()]).map_err(anyhow::Error::msg)?;
        let opts = loadr_config::LoadOptions::new();
        load_script(&copy.args, &opts).context("the test would not run from an archive")?;
    }
    // Scripts and variables can have secrets in them. A new file, so that nobody has the
    // old one open or wider permissions stay.
    let written = (|| {
        let dir = args
            .output
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty());
        let mut file = tempfile::NamedTempFile::new_in(dir.unwrap_or(Path::new(".")))?;
        std::io::Write::write_all(&mut file, &packed)?;
        file.persist(&args.output)?;
        std::io::Result::Ok(())
    })();
    written.with_context(|| format!("cannot write {}", args.output.display()))?;
    let count = test.files.len();
    println!("{} ({count} files)", args.output.display());
    Ok(0)
}

fn pack(mut about: About, test: &Path, files: &BTreeSet<PathBuf>) -> anyhow::Result<Vec<u8>> {
    let mut root = test.canonicalize()?;
    root.pop();
    while !files.iter().all(|file| file.starts_with(&root)) {
        anyhow::ensure!(root.pop(), "the test's files are on different drives");
    }
    let inside = |file: &Path| -> anyhow::Result<String> {
        let parts = file.strip_prefix(&root)?.iter().map(|part| part.to_str());
        let parts: Option<Vec<_>> = parts.collect();
        let parts = parts.with_context(|| format!("{} is not UTF-8", file.display()))?;
        Ok(parts.join("/"))
    };
    about.test = inside(&test.canonicalize()?)?;

    let mut tar = tar::Builder::new(Vec::new());
    let mut add = |name: &str, content: &[u8]| {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        tar.append_data(&mut header, name, content)
    };
    add(ABOUT, &serde_json::to_vec_pretty(&about)?)?;
    for file in files {
        let content = std::fs::read(file).with_context(|| format!("{}", file.display()))?;
        add(&format!("{FILES}/{}", inside(file)?), &content)?;
    }
    Ok(tar.into_inner()?)
}

pub fn is_archive(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "tar")
}

/// An archive's files, for as long as this exists, and how to run them.
pub struct Unpacked {
    dir: tempfile::TempDir,
    pub args: TestArgs,
}

impl Unpacked {
    fn files(&self) -> PathBuf {
        self.dir.path().join(FILES)
    }
}

fn unpack(archive: &[u8]) -> anyhow::Result<Unpacked> {
    let dir = tempfile::Builder::new().prefix("loadr-").tempdir()?;
    let mut about = None;
    for entry in tar::Archive::new(archive).entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let mut content = Vec::new();
        if path == Path::new(ABOUT) {
            entry.read_to_end(&mut content)?;
            about = Some(serde_json::from_slice::<About>(&content)?);
            continue;
        }
        let plain = path
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        let is_file = entry.header().entry_type().is_file();
        anyhow::ensure!(about.is_some(), "it was not made by `loadr archive`");
        anyhow::ensure!(
            plain && is_file && path.starts_with(FILES),
            "{} should not be in it",
            path.display()
        );
        entry.read_to_end(&mut content)?;
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap_or(dir.path()))?;
        std::fs::write(path, content)?;
    }
    let about = about.context("it was not made by `loadr archive`")?;
    let test = dir.path().join(FILES).join(&about.test);
    let inside = |test: PathBuf| {
        test.starts_with(dir.path().canonicalize().ok()?)
            .then_some(test)
    };
    let test = test.canonicalize().ok().and_then(inside);
    let args = TestArgs {
        test: test.context("its test is missing")?,
        env: about.env,
        no_system_env: about.no_system_env,
        archived: about.layers,
        ..Default::default()
    };
    loadr_js::provide(about.modules);
    Ok(Unpacked { dir, args })
}

/// If `args` name an archive, make them name the test in it.
pub fn open_archive(args: &mut TestArgs) -> anyhow::Result<Option<Unpacked>> {
    if !is_archive(&args.test) {
        return Ok(None);
    }
    let path = args.test.display().to_string();
    let bytes = std::fs::read(&args.test).with_context(|| path.clone())?;
    let mut unpacked = unpack(&bytes).with_context(|| format!("cannot use the archive {path}"))?;
    loadr_core::script::allow_reads(&[unpacked.files()]).map_err(anyhow::Error::msg)?;
    let inner = std::mem::take(&mut unpacked.args);
    args.test = inner.test;
    args.archived = inner.archived;
    args.no_system_env |= inner.no_system_env;
    // The test's own variables: an archive does not change how this program works.
    let mut given = Vec::new();
    for entry in inner.env {
        let name = |entry: &str| entry.split_once('=').map(|(name, _)| name.to_string());
        if args.env.iter().any(|other| name(other) == name(&entry)) {
            continue;
        }
        match entry.split_once('=') {
            Some((name, value)) => given.push((name.to_string(), value.to_string())),
            None => args.env.push(entry),
        }
    }
    args.given = given.iter().map(|(name, _)| name.clone()).collect();
    loadr_core::script::give_env(given);
    Ok(Some(unpacked))
}

pub fn deps(mut args: DepsArgs) -> anyhow::Result<i32> {
    let unpacked = open_archive(&mut args.source)?;
    let test = open(&args.source)?;
    let remote = loadr_js::fetched().into_iter().collect::<BTreeMap<_, _>>();
    let mut modules = BTreeSet::new();
    let texts = test
        .files
        .iter()
        .filter(|file| script_test::is_script(file));
    let texts = texts.filter_map(|file| std::fs::read_to_string(file).ok());
    let sources: Vec<_> = texts.chain(remote.values().cloned()).collect();
    for text in &sources {
        modules.extend(loadr_js::builtin_imports(text));
    }
    let remote: Vec<_> = remote.into_keys().collect();
    // In an archive, by their place there.
    let root = unpacked.and_then(|unpacked| unpacked.files().canonicalize().ok());
    let shown = |file: &PathBuf| {
        let inside = root.as_ref().and_then(|root| file.strip_prefix(root).ok());
        let parts = inside.map(|inside| inside.iter().map(|part| part.to_string_lossy()));
        parts.map_or_else(
            || file.display().to_string(),
            |parts| parts.collect::<Vec<_>>().join("/"),
        )
    };
    let files: Vec<_> = test.files.iter().map(shown).collect();
    if args.json {
        let all = serde_json::json!({
            "files": files, "modules": modules, "remote_modules": remote,
        });
        println!("{}", serde_json::to_string_pretty(&all)?);
        return Ok(0);
    }
    for (title, items) in [
        ("Files", files),
        ("Built-in modules", modules.into_iter().collect()),
        ("Remote modules", remote),
    ] {
        if !items.is_empty() {
            println!("{title}\n  {}", items.join("\n  "));
        }
    }
    Ok(0)
}

/// Whether `text` is `${name}` and nothing else.
fn is_reference(text: &str) -> bool {
    let name = text.strip_prefix("${").and_then(|t| t.strip_suffix('}'));
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    name.is_some_and(|name| name.chars().all(plain))
}

/// Replace what is written into a test but is nobody's business. In YAML tests, but
/// not in scripts, `${name}` only says where a value comes from.
fn hide(value: &mut Value, is_script: bool) {
    const SECRET: [&str; 8] = [
        "password",
        "passphrase",
        "secret",
        "token",
        "authorization",
        "cookie",
        "api-key",
        "apikey",
    ];
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| hide(item, is_script)),
        Value::Object(fields) => {
            for (name, value) in fields {
                let name = name.to_lowercase().replace('_', "-");
                match value {
                    Value::String(text) if SECRET.iter().any(|secret| name.contains(secret)) => {
                        if is_script || !is_reference(text) {
                            *text = "***".to_string();
                        }
                    }
                    value => hide(value, is_script),
                }
            }
        }
        _ => {}
    }
}

pub fn inspect(mut args: InspectArgs) -> anyhow::Result<i32> {
    let _unpacked = open_archive(&mut args.source)?;
    let test = open(&args.source)?;
    let is_script = script_test::is_script(&args.source.test);
    let mut shown = match is_script {
        true => Value::from(test.options),
        false => serde_json::to_value(&test.plan)?,
    };
    if let Some(Value::Array(identities)) = shown.get_mut("tlsAuth") {
        let keys = identities
            .iter_mut()
            .filter_map(|identity| identity.get_mut("key"));
        keys.for_each(|key| *key = "***".into());
    }
    hide(&mut shown, is_script);
    if args.execution_requirements {
        let (duration, vus) = test.plan.requirements().map_err(anyhow::Error::msg)?;
        let duration = duration.map(|time| loadr_config::Dur(time).to_string().replace(' ', ""));
        let names = match is_script {
            true => ["totalDuration", "maxVUs"],
            false => ["total_duration", "max_vus"],
        };
        shown[names[0]] = duration.into();
        shown[names[1]] = vus.into();
    }
    println!("{}", serde_json::to_string_pretty(&shown)?);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_hides_secrets() {
        let mut shown = serde_json::json!({
            "tls": { "key_password": "hunter2", "ca_file": "ca.pem" },
            "headers": [{ "Authorization": "Bearer hunter2", "X-Api-Key": "${env.KEY}" }],
        });
        let mut script = shown.clone();
        hide(&mut shown, false);
        let mut hidden = serde_json::json!({
            "tls": { "key_password": "***", "ca_file": "ca.pem" },
            "headers": [{ "Authorization": "***", "X-Api-Key": "${env.KEY}" }],
        });
        assert_eq!(shown, hidden);
        hide(&mut script, true);
        hidden["headers"][0]["X-Api-Key"] = "***".into();
        assert_eq!(script, hidden);
        assert!(!is_reference("Bearer hunter2${env.KEY}") && !is_reference("${js: 'hunter2'}"));
    }

    fn packed(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, content) in entries {
            let mut header = tar::Header::new_gnu();
            // `append_data` refuses such names.
            header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            header.set_size(content.len() as u64);
            header.set_entry_type(match content.is_empty() {
                true => tar::EntryType::Symlink,
                false => tar::EntryType::Regular,
            });
            header.set_cksum();
            tar.append(&header, *content).expect("append");
        }
        tar.into_inner().expect("tar")
    }

    #[test]
    fn archives_stay_in_their_directory() {
        let about = |test: &str| {
            format!(
                r#"{{"loadr":"1","test":"{test}","env":[],"no_system_env":false,
                    "below":{{}},"above":{{}},"modules":{{}}}}"#
            )
        };
        let good = about("a/t.js");
        let test: (&str, &[u8]) = ("files/a/t.js", b"x");
        let fine = packed(&[(ABOUT, good.as_bytes()), test]);
        let unpacked = unpack(&fine).expect("archive");
        assert_eq!(std::fs::read(&unpacked.args.test).expect("read"), b"x");

        for bad in ["files/../../evil", "/evil", "evil", "../evil"] {
            let archive = packed(&[(ABOUT, good.as_bytes()), test, (bad, b"x")]);
            assert!(unpack(&archive).is_err(), "{bad}");
        }
        let link = packed(&[(ABOUT, good.as_bytes()), test, ("files/link", b"")]);
        assert!(unpack(&link).is_err());
        for outside in ["../loadr.json", "/etc/hostname", "missing.js"] {
            let outside = about(outside);
            assert!(unpack(&packed(&[(ABOUT, outside.as_bytes()), test])).is_err());
        }
        assert!(unpack(&packed(&[test])).is_err());
        assert!(unpack(b"nothing").is_err());
    }
}
