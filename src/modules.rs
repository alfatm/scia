//! Which module a Rust file is. A path in the code names a function by its module, `output::share`, and the server tells
//! only what stands in the file.

use std::path::Path;

/// The directories of a package whose files are crates of their own, or modules of such.
const OF_CRATES: [&str; 4] = ["tests", "benches", "examples", "build"];

/// By where the file stands. What a `#[path]` attribute says is not known.
pub struct Module {
    /// From the top of the library or the program; empty for the top itself. `None` for what only `crate` leads to: no
    /// other crate can name what a test defines, and its helper is not what `parser::parse` means.
    names: Option<Vec<String>>,
    /// What a path calls this crate: `crate`, its package, its library.
    crates: Vec<String>,
    /// Behind `crate` in a crate of its own. `tests/a.rs` is one, or the module `a` of another file there.
    own: Vec<Vec<String>>,
}

impl Module {
    /// `None` for what is no Rust file. `file` is relative to `root`.
    pub fn of(root: &Path, file: &str) -> Option<Self> {
        let path = file.strip_suffix(".rs")?;
        let mut directories = Path::new(file).ancestors().skip(1);
        let of_crate = directories.find(|above| root.join(above).join("Cargo.toml").is_file());
        let above = of_crate.map_or(0, |directory| directory.components().count());
        let mut parts: Vec<&str> = path.split('/').skip(above).collect();
        let is_directory = parts.len() > 1 && parts.last() == Some(&"mod");
        if is_directory {
            parts.pop();
        }
        let owned =
            |parts: &[&str]| -> Vec<String> { parts.iter().map(|&part| part.to_owned()).collect() };
        let Some(directory) = of_crate else {
            return Some(Self {
                names: Some(owned(&parts)),
                crates: Vec::new(),
                own: Vec::new(),
            });
        };
        let own = match parts[..] {
            ["src", "bin", ref own @ ..] if !own.is_empty() => Some(own),
            [first, ref own @ ..] if OF_CRATES.contains(&first) => Some(own),
            _ => None,
        };
        if let Some(own) = own {
            let mut places = vec![owned(own)];
            match own {
                [_] if is_directory => {}
                [] | [_] | [_, "main"] => places.push(Vec::new()),
                [_, inner @ ..] => places.push(owned(inner)),
            }
            return Some(Self {
                names: None,
                crates: Vec::new(),
                own: places,
            });
        }
        let in_source = parts.len() > 1 && parts[0] == "src";
        if in_source {
            parts.remove(0);
        }
        let directory = root.join(directory);
        let program = parts == ["main"] && directory.join("src/lib.rs").is_file();
        let named = if program {
            // Its package is the library beside it.
            Vec::new()
        } else {
            let manifest = std::fs::read_to_string(directory.join("Cargo.toml"));
            named_in(&manifest.unwrap_or_default())
        };
        if parts == ["lib"] || parts == ["main"] {
            parts.clear();
        }
        Some(Self {
            names: Some(owned(&parts)),
            crates: ["crate".to_owned()].into_iter().chain(named).collect(),
            own: Vec::new(),
        })
    }

    /// Whether the path leads to it: `b`, `a::b`, `crate::a::b` and `package::a::b` do to the module `a::b`.
    pub fn is_at(&self, path: &[String]) -> bool {
        let same = |names: &[String], path: &[String]| {
            let mut pairs = names.iter().zip(path);
            names.len() == path.len() && pairs.all(|(name, part)| name == bare(part))
        };
        let Some((first, rest)) = path.split_first() else {
            return false;
        };
        let by_name = self.names.as_ref().is_some_and(|names| {
            let end = names.len().checked_sub(path.len());
            end.is_some_and(|end| same(&names[end..], path))
                || self.crates.contains(first) && same(names, rest)
        });
        by_name || first == "crate" && self.own.iter().any(|names| same(names, rest))
    }
}

/// The file of `r#type` is `type.rs`.
fn bare(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// The names of the package and of its library, as the code writes them.
fn named_in(manifest: &str) -> Vec<String> {
    let mut section = "";
    let mut names = Vec::new();
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line.split(['#', ' ']).next().unwrap_or_default();
        }
        let value = line.strip_prefix("name").map(str::trim_start);
        let value = value.and_then(|value| value.strip_prefix('='));
        let value = value.and_then(|value| value.split(['"', '\'']).nth(1));
        let value = value.filter(|_| ["[package]", "[lib]"].contains(&section));
        names.extend(value.map(|name| name.replace('-', "_")));
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_the_module_that_its_place_says() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir_all(root.join("core-text/src")).unwrap();
        std::fs::write(root.join("core-text/src/lib.rs"), "").unwrap();
        let manifest = "[package]\nname = \"app\"\n[[bin]]\nname = \"other\"\n";
        std::fs::write(root.join("Cargo.toml"), manifest).unwrap();
        let manifest = "[package] # own\nname= 'core-text'\n\n[lib]\nname = \"words\"\n[dependencies]\nname = \"1\"\n";
        std::fs::write(root.join("core-text/Cargo.toml"), manifest).unwrap();
        for (file, paths, others) in [
            (
                "src/a/b.rs",
                &["b", "a::b", "crate::a::b", "app::a::b"][..],
                &["a", "crate::b", "src::a::b", "other::a::b", "x::b"][..],
            ),
            ("src/a/mod.rs", &["a", "crate::a"], &["mod", "a::mod"]),
            ("src/main.rs", &["crate", "app"], &["main"]),
            ("src/a/main.rs", &["main", "a::main"], &["a"]),
            (
                "src/bin/tool.rs",
                &["crate", "crate::tool"],
                &["tool", "app"],
            ),
            ("src/bin/tool/main.rs", &["crate"], &["main", "tool", "app"]),
            ("src/type.rs", &["r#type", "crate::r#type"], &["app"]),
            ("build.rs", &["crate"], &["build", "app"]),
            ("tests/a.rs", &["crate", "crate::a"], &["a", "app::a"]),
            ("tests/it/main.rs", &["crate"], &["it", "main", "app"]),
            (
                "tests/it/a.rs",
                &["crate::a", "crate::it::a"],
                &["a", "it::a", "crate"],
            ),
            (
                "tests/common/mod.rs",
                &["crate::common"],
                &["common", "crate"],
            ),
            (
                "core-text/src/a.rs",
                &["a", "core_text::a", "words::a", "crate::a"],
                &["app::a", "src::a", "core-text::a"],
            ),
            ("core-text/src/lib.rs", &["crate", "words"], &["lib", "src"]),
            ("core-text/src/main.rs", &["crate"], &["words", "main"]),
        ] {
            let module = Module::of(root, file).unwrap();
            let is_at = |path: &str| {
                let path: Vec<String> = path.split("::").map(str::to_owned).collect();
                module.is_at(&path)
            };
            for path in paths {
                assert!(is_at(path), "{path} is {file}");
            }
            for path in others {
                assert!(!is_at(path), "{path} is not {file}");
            }
        }
        assert!(Module::of(root, "src/a.ts").is_none());
        assert!(!Module::of(root, "src/a.rs").unwrap().is_at(&[]));
    }

    #[test]
    fn without_a_manifest_only_the_place_counts() {
        let directory = tempfile::tempdir().unwrap();
        let module = Module::of(directory.path(), "src/a.rs").unwrap();
        let is_at = |path: &[&str]| {
            module.is_at(&path.iter().map(|&part| part.to_owned()).collect::<Vec<_>>())
        };
        assert!(is_at(&["a"]) && !is_at(&["crate", "a"]));
    }
}
