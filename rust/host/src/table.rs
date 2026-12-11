//! Package table parsing, mirroring `ryoku/cli/internal/host/table.go`.
//!
//! Reads TSV files that translate Arch package names to distribution-specific
//! equivalents. The format is:
//!
//! ```text
//! arch    void    lanes       notes
//! package-name    void-name-or-@repo-or--    lane1,lane2    optional notes
//! ```

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};

/// One row in a package translation table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageMapping {
    /// The distribution-specific package names. For `@repo` mappings, this
    /// contains the Arch name itself; for `-` mappings, it is empty.
    pub names: Vec<String>,
    /// The lanes this package belongs to (e.g., "core", "extra").
    pub lanes: Vec<String>,
    /// Special marker: `@repo` means the package name is the same as Arch,
    /// `-` means the package is intentionally unmapped.
    pub special: String,
    /// Optional notes about the mapping.
    pub note: String,
}

/// A package translation table, keyed by Arch package name.
pub type PackageTable = HashMap<String, PackageMapping>;

/// Reads a package table from a TSV file for a specific distribution.
///
/// Mirrors Go's `readPackageTableFor`. The `distribution` parameter names the
/// column to read (e.g., "void" for XBPS, "fedora" for DNF).
pub fn read_package_table(path: &str, distribution: &str) -> Result<PackageTable, String> {
    let file = File::open(path).map_err(|e| format!("{}: {}", path, e))?;
    let reader = BufReader::new(file);

    let mut table = PackageTable::new();
    let mut line_no = 0;
    let mut header_found = false;

    for line_result in reader.lines() {
        line_no += 1;
        let line = line_result.map_err(|e| format!("{}:{}: {}", path, line_no, e))?;

        // Strip only trailing \r (lines() already strips \n); preserve tabs
        let stripped = line.trim_end_matches('\r');
        let leading = stripped.trim_start();
        if leading.is_empty() || leading.starts_with('#') {
            continue;
        }

        let fields: Vec<&str> = stripped.split('\t').collect();

        if !header_found {
            header_found = true;
            if fields.len() != 4
                || fields[0] != "arch"
                || fields[1] != distribution
                || fields[2] != "lanes"
                || fields[3] != "notes"
            {
                return Err(format!("{}:{}: invalid header", path, line_no));
            }
            continue;
        }

        if fields.len() != 4 || fields[0].is_empty() || fields[1].is_empty() || fields[2].is_empty()
        {
            return Err(format!("{}:{}: malformed package row", path, line_no));
        }

        if table.contains_key(fields[0]) {
            return Err(format!(
                "{}:{}: duplicate package {}",
                path, line_no, fields[0]
            ));
        }

        let mut mapping = PackageMapping {
            names: Vec::new(),
            lanes: fields[2].split(',').map(str::to_string).collect(),
            special: String::new(),
            note: fields[3].trim().to_string(),
        };

        match fields[1] {
            "@repo" => {
                if mapping.note.is_empty() {
                    return Err(format!("{}:{}: special mapping needs notes", path, line_no));
                }
                mapping.names.push(fields[0].to_string());
            }
            "@fetch" => {
                return Err(format!("{}:{}: @fetch mappings are retired", path, line_no));
            }
            "-" => {
                mapping.special = "-".to_string();
            }
            _ => {
                mapping.names = fields[1].split_whitespace().map(str::to_string).collect();
                if mapping.names.is_empty() {
                    return Err(format!("{}:{}: empty package mapping", path, line_no));
                }
            }
        }

        table.insert(fields[0].to_string(), mapping);
    }

    if !header_found {
        return Err(format!("{}: missing header", path));
    }

    Ok(table)
}

/// Translates one Arch package name using a table, mirroring Go's
/// `translatePackage`: an unmapped name keeps its identity.
pub fn translate_package(table: &PackageTable, name: &str) -> PackageMapping {
    if let Some(mapping) = table.get(name) {
        return mapping.clone();
    }
    PackageMapping {
        names: vec![name.to_string()],
        lanes: Vec::new(),
        special: String::new(),
        note: String::new(),
    }
}

/// Translates Arch package names using a table, returning (native, unavailable).
///
/// Mirrors Go's `translatePackages`: a row with any `Special` marker is
/// unavailable, native names are deduplicated in first-use order, and
/// packages not in the table pass through unchanged.
pub fn translate_packages(table: &PackageTable, packages: &[String]) -> (Vec<String>, Vec<String>) {
    let mut native: Vec<String> = Vec::new();
    let mut unavailable = Vec::new();

    for name in packages {
        let mapping = translate_package(table, name);
        if !mapping.special.is_empty() {
            unavailable.push(name.clone());
            continue;
        }
        for native_name in mapping.names {
            if !native.contains(&native_name) {
                native.push(native_name);
            }
        }
    }

    (native, unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_temp_table(name: &str, content: &str) -> String {
        let dir = crate::testutil::temp_dir("table-test");
        let path = dir.join(name);
        let mut file = File::create(&path).unwrap();
        file.write_all(content.as_bytes()).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn read_package_table_basic() {
        let content = "arch\tvoid\tlanes\tnotes\nbase-devel\tmake gcc\tcore\tBuild tools\nlinux-headers\t@repo\tkernel\tSame name\nunavailable-pkg\t-\textra\tNot available\n";
        let path = write_temp_table("void.tsv", content);
        let table = read_package_table(&path, "void").unwrap();

        assert_eq!(table.len(), 3);

        let base_devel = table.get("base-devel").unwrap();
        assert_eq!(base_devel.names, vec!["make", "gcc"]);
        assert_eq!(base_devel.lanes, vec!["core"]);

        let linux_headers = table.get("linux-headers").unwrap();
        assert_eq!(linux_headers.names, vec!["linux-headers"]);
        assert_eq!(linux_headers.special, "");

        let unavailable = table.get("unavailable-pkg").unwrap();
        assert_eq!(unavailable.special, "-");
        assert!(unavailable.names.is_empty());
    }

    #[test]
    fn read_package_table_invalid_header() {
        let content = "wrong\theader\n";
        let path = write_temp_table("bad.tsv", content);
        let result = read_package_table(&path, "void");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("invalid header"));
    }

    #[test]
    fn read_package_table_duplicate() {
        let content = "arch\tvoid\tlanes\tnotes\npkg\tpkg1\tcore\t\npkg\tpkg2\tcore\t\n";
        let path = write_temp_table("dup.tsv", content);
        let result = read_package_table(&path, "void");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("duplicate"));
    }

    #[test]
    fn translate_packages_basic() {
        let mut table = PackageTable::new();
        table.insert(
            "base-devel".to_string(),
            PackageMapping {
                names: vec!["make".to_string(), "gcc".to_string()],
                lanes: vec!["core".to_string()],
                special: String::new(),
                note: String::new(),
            },
        );
        table.insert(
            "unavailable".to_string(),
            PackageMapping {
                names: Vec::new(),
                lanes: vec![],
                special: "-".to_string(),
                note: String::new(),
            },
        );

        let packages = vec![
            "base-devel".to_string(),
            "unavailable".to_string(),
            "unknown".to_string(),
        ];
        let (native, unavailable) = translate_packages(&table, &packages);

        assert_eq!(native, vec!["make", "gcc", "unknown"]);
        assert_eq!(unavailable, vec!["unavailable"]);
    }

    #[test]
    fn translate_packages_dedups_and_honors_any_special() {
        let mut table = PackageTable::new();
        table.insert(
            "base-devel".to_string(),
            PackageMapping {
                names: vec!["make".to_string(), "gcc".to_string()],
                lanes: vec!["core".to_string()],
                special: String::new(),
                note: String::new(),
            },
        );
        table.insert(
            "marked".to_string(),
            PackageMapping {
                names: vec!["marked".to_string()],
                lanes: vec!["core".to_string()],
                special: "-".to_string(),
                note: String::new(),
            },
        );
        let packages = vec![
            "base-devel".to_string(),
            "make".to_string(),
            "base-devel".to_string(),
            "marked".to_string(),
        ];
        let (native, unavailable) = translate_packages(&table, &packages);
        assert_eq!(native, vec!["make", "gcc"]);
        assert_eq!(unavailable, vec!["marked"]);
    }

    #[test]
    fn read_package_table_rejects_retired_fetch() {
        let content = "arch\tvoid\tlanes\tnotes\nfont-pkg\t@fetch\tdesktop\tdownloaded\n";
        let path = write_temp_table("fetch.tsv", content);
        let result = read_package_table(&path, "void");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("@fetch mappings are retired"));
    }
}
