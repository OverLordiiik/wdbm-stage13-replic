//! Список лицензий библиотек для окна «О программе → Лицензии библиотек».
//!
//! Выполняется при сборке (подключается из `build.rs`): берёт имена и версии
//! библиотек из `Cargo.lock`, лицензию каждой — из её `Cargo.toml` в каталоге
//! исходников Cargo (`registry/src`), группирует по лицензиям и записывает
//! текст в `OUT_DIR`. Сеть не нужна. Если что-то не нашлось, сборка не
//! падает: у библиотеки будет пометка «лицензия не определена».

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Метка для библиотек, у которых лицензию определить не удалось.
pub const UNKNOWN: &str = "лицензия не определена (см. страницу библиотеки на crates.io)";

/// Библиотека из `Cargo.lock` (только из реестра: свои крейты пропускаются).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Package {
    pub name: String,
    pub version: String,
}

/// Разбор `Cargo.lock`: пакеты с источником `registry+…` или `git+…`.
pub fn parse_lock(text: &str) -> Vec<Package> {
    let mut out = Vec::new();
    let (mut name, mut version, mut external) = (None, None, false);
    let mut flush =
        |name: &mut Option<String>, version: &mut Option<String>, external: &mut bool| {
            if let (Some(n), Some(v)) = (name.take(), version.take()) {
                if *external {
                    out.push(Package {
                        name: n,
                        version: v,
                    });
                }
            }
            *external = false;
        };
    for line in text.lines() {
        let line = line.trim();
        if line == "[[package]]" {
            flush(&mut name, &mut version, &mut external);
        } else if let Some(v) = quoted(line, "name") {
            name = Some(v);
        } else if let Some(v) = quoted(line, "version") {
            version = Some(v);
        } else if let Some(v) = quoted(line, "source") {
            external = v.starts_with("registry+") || v.starts_with("git+");
        }
    }
    flush(&mut name, &mut version, &mut external);
    out.sort();
    out.dedup();
    out
}

/// `key = "value"` → `value`.
fn quoted(line: &str, key: &str) -> Option<String> {
    let rest = line.strip_prefix(key)?.trim_start().strip_prefix('=')?;
    let rest = rest.trim();
    let rest = rest.strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_string())
}

/// Значение `license` из раздела `[package]` файла `Cargo.toml`.
pub fn license_from_manifest(text: &str) -> Option<String> {
    let mut in_package = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package {
            if let Some(v) = quoted(line, "license") {
                let v = v.trim().to_string();
                if !v.is_empty() {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// Каталоги исходников реестра Cargo (`<CARGO_HOME>/registry/src/*`).
pub fn registry_sources(cargo_home: &Path) -> Vec<PathBuf> {
    let src = cargo_home.join("registry").join("src");
    fs::read_dir(src)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// Лицензия библиотеки по её каталогу исходников.
pub fn find_license(sources: &[PathBuf], p: &Package) -> Option<String> {
    let dir = format!("{}-{}", p.name, p.version);
    sources.iter().find_map(|root| {
        let manifest = fs::read_to_string(root.join(&dir).join("Cargo.toml")).ok()?;
        license_from_manifest(&manifest)
    })
}

/// Группировка по лицензиям: лицензия → список «имя версия».
pub fn group(pairs: Vec<(Package, Option<String>)>) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (p, lic) in pairs {
        map.entry(lic.unwrap_or_else(|| UNKNOWN.to_string()))
            .or_default()
            .push(format!("{} {}", p.name, p.version));
    }
    for v in map.values_mut() {
        v.sort();
        v.dedup();
    }
    map
}

/// Текст для окна: заголовок группы и список через запятую.
pub fn render(groups: &BTreeMap<String, Vec<String>>) -> String {
    let mut s = String::new();
    for (lic, names) in groups {
        s.push_str(&format!(
            "{lic} ({}):\n{}\n\n",
            names.len(),
            names.join(", ")
        ));
    }
    s.trim_end().to_string()
}

fn cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|h| PathBuf::from(h).join(".cargo"))
        })
}

/// Строит текст по `Cargo.lock`; всегда возвращает какой-то текст.
pub fn generate(lock_file: &Path) -> String {
    let Ok(lock) = fs::read_to_string(lock_file) else {
        return "Список недоступен: файл Cargo.lock не найден при сборке.".to_string();
    };
    let packages = parse_lock(&lock);
    let sources = cargo_home()
        .map(|h| registry_sources(&h))
        .unwrap_or_default();
    let pairs = packages
        .into_iter()
        .map(|p| {
            let lic = find_license(&sources, &p);
            (p, lic)
        })
        .collect();
    render(&group(pairs))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = r#"
version = 3

[[package]]
name = "serde"
version = "1.0.200"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "abc"

[[package]]
name = "wdbm-core"
version = "0.13.2"

[[package]]
name = "slint"
version = "1.19.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "serde",
]

[[package]]
name = "serde"
version = "1.0.200"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;

    #[test]
    fn lock_has_only_external_unique_packages() {
        let p = parse_lock(LOCK);
        let names: Vec<_> = p.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["serde", "slint"]);
        assert_eq!(p[0].version, "1.0.200");
    }

    #[test]
    fn license_is_read_only_from_package_section() {
        let toml = "[package]\nname = \"x\"\nversion = \"1.0.0\"\nlicense = \"MIT OR Apache-2.0\"\n\n[dependencies]\nlicense = \"nope\"\n";
        assert_eq!(
            license_from_manifest(toml).as_deref(),
            Some("MIT OR Apache-2.0")
        );
        let other = "[dependencies]\nlicense = \"nope\"\n[package]\nname=\"x\"\n";
        assert_eq!(license_from_manifest(other), None);
        assert_eq!(license_from_manifest("[package]\nlicense = \"\"\n"), None);
        assert_eq!(
            license_from_manifest("[package]\nlicense-file = \"LICENSE\"\n"),
            None
        );
    }

    #[test]
    fn groups_sorts_and_marks_unknown() {
        let pk = |n: &str| Package {
            name: n.into(),
            version: "1.0.0".into(),
        };
        let g = group(vec![
            (pk("b"), Some("MIT".into())),
            (pk("a"), Some("MIT".into())),
            (pk("c"), Some("Apache-2.0".into())),
            (pk("d"), None),
            (pk("a"), Some("MIT".into())),
        ]);
        assert_eq!(g["MIT"], ["a 1.0.0", "b 1.0.0"]);
        assert_eq!(g[UNKNOWN], ["d 1.0.0"]);
        let text = render(&g);
        assert!(text.starts_with("Apache-2.0 (1):\nc 1.0.0\n\nMIT (2):\na 1.0.0, b 1.0.0"));
        assert!(text.ends_with("d 1.0.0"));
    }

    #[test]
    fn finds_license_in_fake_registry() {
        let root = std::env::temp_dir().join(format!("wdbm-lic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let krate = root.join("registry/src/index-abc/serde-1.0.200");
        fs::create_dir_all(&krate).unwrap();
        fs::write(
            krate.join("Cargo.toml"),
            "[package]\nname = \"serde\"\nlicense = \"MIT OR Apache-2.0\"\n",
        )
        .unwrap();
        let sources = registry_sources(&root);
        assert_eq!(sources.len(), 1);
        let p = Package {
            name: "serde".into(),
            version: "1.0.200".into(),
        };
        assert_eq!(
            find_license(&sources, &p).as_deref(),
            Some("MIT OR Apache-2.0")
        );
        let missing = Package {
            name: "serde".into(),
            version: "9.9.9".into(),
        };
        assert_eq!(find_license(&sources, &missing), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn generate_never_fails() {
        let out = generate(Path::new("/definitely/missing/Cargo.lock"));
        assert!(out.contains("Cargo.lock"));
    }
}
