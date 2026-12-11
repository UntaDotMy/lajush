//! YAML in and out of jq's values, for `yq`: documents read with
//! yaml-rust2, and values written with its emitter.

use jaq_json::Val;
use yaml_rust2::{Yaml, YamlEmitter, YamlLoader};

/// Every document in `text`, as a value each.
pub(crate) fn read(text: &str) -> Result<Vec<Val>, String> {
    let docs = YamlLoader::load_from_str(text).map_err(|e| e.to_string())?;
    Ok(docs.iter().map(to_val).collect())
}

fn to_val(y: &Yaml) -> Val {
    match y {
        Yaml::Null | Yaml::BadValue | Yaml::Alias(_) => Val::Null,
        Yaml::Boolean(b) => Val::Bool(*b),
        Yaml::Integer(i) => Val::Num(jaq_json::Num::from_integral(*i)),
        // As jq reads the number when YAML writes it as JSON would; else
        // (`.inf`, `1_000.5`) as YAML reads it.
        Yaml::Real(text) => jaq_json::read::parse_single_num(text.as_bytes())
            .map(Val::Num)
            .or_else(|| y.as_f64().map(Val::from))
            .unwrap_or_else(|| Val::from(text.clone())),
        Yaml::String(s) => Val::from(s.clone()),
        Yaml::Array(items) => items.iter().map(to_val).collect(),
        Yaml::Hash(map) => {
            let mut m = jaq_json::Map::default();
            for (k, v) in map {
                m.insert(Val::from(key_text(k)), to_val(v));
            }
            Val::obj(m)
        }
    }
}

/// A mapping key as the string a JSON object needs.
fn key_text(k: &Yaml) -> String {
    match k {
        Yaml::String(s) | Yaml::Real(s) => s.clone(),
        Yaml::Integer(i) => i.to_string(),
        Yaml::Boolean(b) => b.to_string(),
        Yaml::Null | Yaml::BadValue | Yaml::Alias(_) => "null".to_owned(),
        Yaml::Array(_) | Yaml::Hash(_) => {
            let mut out = String::new();
            let _ = YamlEmitter::new(&mut out).dump(k);
            out.trim_start_matches("---").trim().to_owned()
        }
    }
}

fn from_val(v: &Val) -> Yaml {
    match v {
        // `null`, not the emitter's `~`.
        Val::Null => Yaml::Real("null".to_owned()),
        Val::Bool(b) => Yaml::Boolean(*b),
        Val::Num(n) => match n.as_isize() {
            Some(i) => Yaml::Integer(i as i64),
            None => Yaml::Real(json_text(v)),
        },
        Val::TStr(s) | Val::BStr(s) => Yaml::String(String::from_utf8_lossy(s).into_owned()),
        Val::Arr(items) => Yaml::Array(items.iter().map(from_val).collect()),
        Val::Obj(map) => Yaml::Hash(
            map.iter()
                .map(|(k, v)| {
                    let key = match k {
                        Val::TStr(s) | Val::BStr(s) => String::from_utf8_lossy(s).into_owned(),
                        other => json_text(other),
                    };
                    (Yaml::String(key), from_val(v))
                })
                .collect(),
        ),
    }
}

/// `v` as compact JSON.
fn json_text(v: &Val) -> String {
    let pp = jaq_json::write::Pp { indent: None, sort_keys: false, styles: jaq_json::write::Styles::default(), sep_space: false };
    let mut out = Vec::new();
    let _ = jaq_json::write::write(&mut out, &pp, 0, v);
    String::from_utf8_lossy(&out).into_owned()
}

/// `v` as one YAML document, ending in a newline, without the `---` line
/// that starts it.
pub(crate) fn write(v: &Val) -> String {
    let mut out = String::new();
    let _ = YamlEmitter::new(&mut out).dump(&from_val(v));
    let body = out.strip_prefix("---\n").or_else(|| out.strip_prefix("---")).unwrap_or(&out).trim_start_matches(' ');
    format!("{body}\n")
}

#[cfg(test)]
mod tests {
    use super::{read, write};

    #[test]
    fn values_go_through_yaml_and_back() {
        let docs = read("a: 1\nb: [x, 2.5]\nc: ~\n").unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(write(&docs[0]), "a: 1\nb:\n  - x\n  - 2.5\nc: null\n");
    }
}
