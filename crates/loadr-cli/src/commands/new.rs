//! `loadr new`: write a first test to start from.

use std::path::PathBuf;

use anyhow::Context as _;

const TEMPLATES: [(&str, &str); 3] = [
    ("minimal", include_str!("../../templates/minimal.js")),
    ("protocol", include_str!("../../templates/protocol.js")),
    ("browser", include_str!("../../templates/browser.js")),
];
const YAML: &str = include_str!("../../templates/test.yaml");

#[derive(Debug, clap::Args)]
pub struct NewArgs {
    /// The file to write. One that ends in `.yaml` or `.yml` is a YAML test.
    #[arg(default_value = "script.js")]
    pub file: PathBuf,
    /// What to start from: `minimal`, `protocol`, `browser` or a file of your own.
    #[arg(long, value_name = "NAME|FILE")]
    pub template: Option<String>,
    /// Replace the file if there is one.
    #[arg(short, long)]
    pub force: bool,
}

pub fn execute(args: NewArgs) -> anyhow::Result<i32> {
    let yaml = args
        .file
        .extension()
        .is_some_and(|end| end == "yaml" || end == "yml");
    let name = args.template.as_deref().unwrap_or("minimal");
    let text = match TEMPLATES.iter().find(|(known, _)| *known == name) {
        _ if yaml && args.template.is_none() => YAML.to_string(),
        Some(_) if yaml => anyhow::bail!("the template `{name}` is a script: use a .js file"),
        Some((_, text)) => text.to_string(),
        None => std::fs::read_to_string(name).with_context(|| {
            format!("--template {name}: use minimal, protocol, browser or a file")
        })?,
    };
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    match args.force {
        true => options.create(true).truncate(true),
        false => options.create_new(true),
    };
    let file = args.file.display();
    let mut created = options.open(&args.file).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => {
            anyhow::anyhow!("{file} already exists: use --force to replace it")
        }
        _ => anyhow::anyhow!("{file}: {e}"),
    })?;
    std::io::Write::write_all(&mut created, text.as_bytes())?;
    println!("wrote {file}, start it with: loadr run {file}");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_tests_that_are_valid_and_keeps_what_is_there() {
        let dir = tempfile::tempdir().expect("dir");
        let new = |file: &str, template: Option<&str>, force| {
            let file = dir.path().join(file);
            let template = template.map(str::to_string);
            let args = NewArgs {
                file: file.clone(),
                template,
                force,
            };
            execute(args).map(|_| std::fs::read_to_string(file).expect("read"))
        };
        for (name, _) in TEMPLATES {
            let file = format!("{name}.js");
            new(&file, Some(name), false).expect(name);
        }
        new("a.yaml", None, false).expect("yaml");

        assert!(new("minimal.js", None, false).is_err());
        let own = dir.path().join("browser.js").display().to_string();
        let replaced = new("minimal.js", Some(&own), true).expect("force");
        assert_eq!(replaced, TEMPLATES[2].1);
        assert!(new("b.yaml", Some("browser"), false).is_err());
        assert!(new("c.js", Some("nope"), false).is_err());
        assert!(!dir.path().join("c.js").exists());
    }
}
