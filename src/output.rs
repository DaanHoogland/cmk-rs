//! Rendering API responses: `json`, `text`, `table`, `column` and `csv`, plus the `filter=`
//! and `exclude=` pseudo-parameters.
//!
//! Keys are printed in sorted order everywhere (Go CloudMonkey iterates maps in random order
//! for everything but JSON).

use std::io::{self, Write};

use serde_json::{Map, Value};
use unicode_width::UnicodeWidthStr;

/// Prints `response` (an unwrapped API response object) in `format`.
pub fn print(
    out: &mut dyn Write,
    format: &str,
    response: &Map<String, Value>,
    filter: &[String],
    exclude: &[String],
) -> io::Result<()> {
    let response = filter_response(response, filter, exclude, format);
    match format {
        "json" | "default" => print_json(out, &response),
        "text" => print_text(out, &response),
        "table" => print_table(out, &response, filter),
        "column" => print_column(out, &response, filter),
        "csv" => print_csv(out, &response, filter),
        other => writeln!(out, "Invalid output type `{other}` configured, please fix that!"),
    }
}

pub fn print_json(out: &mut dyn Write, value: &Map<String, Value>) -> io::Result<()> {
    serde_json::to_writer_pretty(&mut *out, value)?;
    writeln!(out)
}

/// The rows of a response value: a list's objects, or a single object as one row.
fn rows(value: &Value) -> Option<Vec<&Map<String, Value>>> {
    match value {
        Value::Array(items) => Some(items.iter().filter_map(Value::as_object).collect()),
        Value::Object(row) => Some(vec![row]),
        _ => None,
    }
}

/// A cell: strings unquoted, null empty, nested values as compact JSON.
fn cell(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

fn filter_response(
    response: &Map<String, Value>,
    filter: &[String],
    exclude: &[String],
    format: &str,
) -> Map<String, Value> {
    if filter.is_empty() && exclude.is_empty() {
        return response.clone();
    }
    let pad_missing = matches!(format, "column" | "csv" | "table");
    let mut filtered = Map::new();
    for (key, value) in response {
        let Some(items) = rows(value) else {
            filtered.insert(key.clone(), value.clone());
            continue;
        };
        let kept: Vec<Value> = items
            .into_iter()
            .filter(|row| !row.is_empty())
            .map(|row| {
                let row: Map<String, Value> = if filter.is_empty() {
                    row.iter()
                        .filter(|(k, _)| !exclude.contains(k))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect()
                } else {
                    filter
                        .iter()
                        .filter_map(|k| match row.get(k) {
                            Some(v) => Some((k.clone(), v.clone())),
                            None if pad_missing => Some((k.clone(), Value::String(String::new()))),
                            None => None,
                        })
                        .collect()
                };
                Value::Object(row)
            })
            .filter(|row| row.as_object().is_some_and(|r| !r.is_empty()))
            .collect();
        match (value, kept.len()) {
            (_, 0) => {}
            (Value::Object(_), _) => {
                filtered.insert(key.clone(), kept.into_iter().next().unwrap());
            }
            _ => {
                filtered.insert(key.clone(), Value::Array(kept));
            }
        }
    }
    filtered
}

fn header(first: &Map<String, Value>, filter: &[String]) -> Vec<String> {
    if filter.is_empty() {
        first.keys().cloned().collect()
    } else {
        filter.to_vec()
    }
}

fn print_text(out: &mut dyn Write, response: &Map<String, Value>) -> io::Result<()> {
    for (key, value) in response {
        if let Some(items) = rows(value) {
            writeln!(out, "{key}:")?;
            for (i, row) in items.iter().enumerate() {
                if i > 0 {
                    writeln!(out, "{}", "=".repeat(80))?;
                }
                for (field, v) in *row {
                    writeln!(out, "{field} = {}", cell(Some(v)))?;
                }
            }
            if let Value::Array(all) = value {
                for scalar in all.iter().filter(|v| !v.is_object()) {
                    writeln!(out, "{}", cell(Some(scalar)))?;
                }
            }
        } else {
            writeln!(out, "{key} = {}", cell(Some(value)))?;
        }
    }
    Ok(())
}

fn print_table(out: &mut dyn Write, response: &Map<String, Value>, filter: &[String]) -> io::Result<()> {
    for (key, value) in response {
        let Some(items) = rows(value) else {
            writeln!(out, "{key} = {}", cell(Some(value)))?;
            continue;
        };
        let items: Vec<_> = items.into_iter().filter(|r| !r.is_empty()).collect();
        let Some(first) = items.first() else { continue };
        writeln!(out, "{key}:")?;
        let header = header(first, filter);
        let body: Vec<Vec<String>> = items
            .iter()
            .map(|row| header.iter().map(|h| cell(row.get(h))).collect())
            .collect();
        let titles: Vec<String> = header.iter().map(|h| h.to_uppercase()).collect();
        let widths: Vec<usize> = (0..header.len())
            .map(|i| {
                body.iter()
                    .map(|r| r[i].width())
                    .chain([titles[i].width()])
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let line = || {
            let mut s = String::from("+");
            for w in &widths {
                s.push_str(&"-".repeat(w + 2));
                s.push('+');
            }
            s
        };
        let row = |cells: &[String]| {
            let mut s = String::from("|");
            for (c, w) in cells.iter().zip(&widths) {
                s.push_str(&format!(" {c}{} |", " ".repeat(w - c.width())));
            }
            s
        };
        writeln!(out, "{}", line())?;
        writeln!(out, "{}", row(&titles))?;
        writeln!(out, "{}", line())?;
        for r in &body {
            writeln!(out, "{}", row(r))?;
        }
        writeln!(out, "{}", line())?;
    }
    Ok(())
}

fn print_column(out: &mut dyn Write, response: &Map<String, Value>, filter: &[String]) -> io::Result<()> {
    for value in response.values() {
        let Some(items) = rows(value) else { continue };
        let items: Vec<_> = items.into_iter().filter(|r| !r.is_empty()).collect();
        let Some(first) = items.first() else { continue };
        let header = header(first, filter);
        let mut table = vec![header.iter().map(|h| h.to_uppercase()).collect::<Vec<_>>()];
        table.extend(items.iter().map(|row| {
            header
                .iter()
                .map(|h| cell(row.get(&h.to_lowercase()).or(row.get(h))))
                .collect()
        }));
        let widths: Vec<usize> = (0..header.len())
            .map(|i| table.iter().map(|r| r[i].width()).max().unwrap_or(0))
            .collect();
        for r in &table {
            let mut line = String::new();
            for (i, (c, w)) in r.iter().zip(&widths).enumerate() {
                line.push_str(c);
                if i + 1 < widths.len() {
                    line.push_str(&" ".repeat(w - c.width() + 3));
                }
            }
            writeln!(out, "{}", line.trim_end())?;
        }
    }
    Ok(())
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) || s.starts_with(' ') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

fn print_csv(out: &mut dyn Write, response: &Map<String, Value>, filter: &[String]) -> io::Result<()> {
    for value in response.values() {
        let Some(items) = rows(value) else { continue };
        let items: Vec<_> = items.into_iter().filter(|r| !r.is_empty()).collect();
        let Some(first) = items.first() else { continue };
        let header = header(first, filter);
        let join = |cells: Vec<String>| cells.iter().map(|c| csv_field(c)).collect::<Vec<_>>().join(",");
        writeln!(out, "{}", join(header.clone()))?;
        for row in &items {
            writeln!(out, "{}", join(header.iter().map(|h| cell(row.get(h))).collect()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn zones() -> Map<String, Value> {
        json!({"count": 2, "zone": [
            {"id": "z1", "name": "Zone A", "networktype": "Advanced", "tags": ["a"]},
            {"id": "z2", "name": "Zone, B", "networktype": "Basic"}
        ]})
        .as_object()
        .unwrap()
        .clone()
    }

    fn render(format: &str, filter: &[&str], exclude: &[&str]) -> String {
        let f: Vec<String> = filter.iter().map(|s| s.to_string()).collect();
        let e: Vec<String> = exclude.iter().map(|s| s.to_string()).collect();
        let mut buf = Vec::new();
        print(&mut buf, format, &zones(), &f, &e).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn json_filter_and_exclude() {
        let v: Value = serde_json::from_str(&render("json", &["name", "missing"], &[])).unwrap();
        assert_eq!(
            v,
            json!({"count": 2, "zone": [{"name": "Zone A"}, {"name": "Zone, B"}]})
        );
        let v: Value = serde_json::from_str(&render("json", &[], &["tags", "networktype"])).unwrap();
        assert_eq!(v["zone"][0], json!({"id": "z1", "name": "Zone A"}));
    }

    #[test]
    fn csv_quotes_and_pads() {
        assert_eq!(
            render("csv", &["name", "missing"], &[]),
            "name,missing\nZone A,\n\"Zone, B\",\n"
        );
    }

    #[test]
    fn column_and_table() {
        assert_eq!(
            render("column", &["id", "name"], &[]),
            "ID   NAME\nz1   Zone A\nz2   Zone, B\n"
        );
        let table = render("table", &["id"], &[]);
        assert_eq!(
            table,
            "count = 2\nzone:\n+----+\n| ID |\n+----+\n| z1 |\n| z2 |\n+----+\n"
        );
    }

    #[test]
    fn text() {
        let text = render("text", &["id"], &[]);
        assert_eq!(
            text,
            format!("count = 2\nzone:\nid = z1\n{}\nid = z2\n", "=".repeat(80))
        );
    }

    #[test]
    fn single_object_responses() {
        let r = json!({"virtualmachine": {"id": "vm1", "nic": [{"id": "n"}]}});
        let mut buf = Vec::new();
        print(&mut buf, "text", r.as_object().unwrap(), &[], &[]).unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "virtualmachine:\nid = vm1\nnic = [{\"id\":\"n\"}]\n"
        );
    }
}
