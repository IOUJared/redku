//! Package table parsing, mirroring `ryoku/cli/internal/host/table.go`.
//! Reads package translation tables in TSV format.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// Package mapping structure, mirroring Go's `packageMapping`.
#[derive(Debug, Clone)]
pub struct PackageMapping {
    pub names: Vec<String>,
    pub lanes: Vec<String>,
    pub special: String,
    pub note: String,
}

/// Package table type, mirroring Go's `packageTable`.
pub type PackageTable = HashMap<String, PackageMapping>;

/// Package translation structure, mirroring Go's `PackageTranslation`.
#[derive(Debug, Clone)]
pub struct PackageTranslation {
    pub names: Vec<String>,
    pub lanes: Vec<String>,
}

/// Reads a package table from a TSV file.
pub fn read_package_table(path: &str, distribution: &str) -> Result<PackageTable, String> {
    let file = File::open(path).map_err(|e| format!("{}: {}", path, e))?;
    let reader = BufReader::new(file);

    let mut table = PackageTable::new();
    let mut line_no = 0;
    let mut header_found = false;

    for line_result in reader.lines() {
        line_no += 1;
        let line = line_result.map_err(|e| format!("{}:{}: {}", path, line_no, e))?;

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let fields: Vec<&str> = trimmed.split('\t').collect();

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
            lanes: fields[2].split(',').map(|s| s.to_string()).collect(),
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
                mapping.names = fields[1]
                    .split_whitespace()
                    .map(|s| s.to_string())
                    .collect();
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

/// Reads package translations for a specific distribution.
pub fn read_package_translations(
    path: &str,
    distribution: &str,
) -> Result<HashMap<String, PackageTranslation>, String> {
    let table = read_package_table(path, distribution)?;
    let mut out = HashMap::with_capacity(table.len());

    for (name, mapping) in table {
        out.insert(
            name,
            PackageTranslation {
                names: mapping.names,
                lanes: mapping.lanes,
            },
        );
    }

    Ok(out)
}
