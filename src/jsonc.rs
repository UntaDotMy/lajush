//! Edits JSON in place, keeping every byte it does not change.
//!
//! Agent clients keep their settings in JSON files that people also edit by
//! hand, some with comments and trailing commas (JSONC). `lajush install`
//! puts one member in such a file and `lajush uninstall` takes it out; both
//! change only that member's text, so layout, comments, a byte-order mark and
//! CRLF line ends stay as they were, and taking out what was put in gives
//! back the same bytes.

/// Makes member `name` of the object at `path` (keys from the top object)
/// an object holding `fields` (each a key and its value as JSON text), making
/// the objects on the path that are missing. If `name` is already there, only
/// the keys in `fields` change: anything else in it (an `env`, say) stays.
/// Returns the new text, which is `text` itself when nothing needed to change.
pub fn set_entry(text: &str, _path: &[&str], _name: &str, _fields: &[(&str, String)]) -> Result<String, String> {
    Ok(text.to_owned())
}

/// Takes member `name` out of the object at `path`, then takes out each
/// object on the path that this leaves empty, from the innermost out, but
/// never the first `keep` of them (the top object never goes). Returns the
/// new text, which is `text` itself when `name` is not there.
pub fn remove_entry(text: &str, _path: &[&str], _name: &str, _keep: usize) -> Result<String, String> {
    Ok(text.to_owned())
}

/// How many objects of `path`, from the outermost, `text` has.
pub fn depth_present(_text: &str, _path: &[&str]) -> Result<usize, String> {
    Ok(0)
}

/// Whether the top object has no members.
pub fn is_empty(_text: &str) -> Result<bool, String> {
    Ok(false)
}

/// Checks that `text` is one JSON object (comments and trailing commas allowed).
pub fn check(_text: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields() -> Vec<(&'static str, String)> {
        vec![("command", r#""C:\\a b\\lajush.exe""#.to_owned()), ("args", r#"["mcp"]"#.to_owned())]
    }

    /// Puts the entry in and takes it out: the text comes back byte for byte.
    fn round_trip(text: &str, path: &[&str]) -> String {
        let keep = depth_present(text, path).unwrap();
        let with = set_entry(text, path, "lajush", &fields()).unwrap();
        check(&with).unwrap();
        let value: serde_json::Value = serde_json::from_str(&strip(&with)).unwrap_or(serde_json::Value::Null);
        if !text.contains("//") && !text.contains(",\n}") && !text.contains(",\r\n}") {
            let mut entry = &value;
            for key in path {
                entry = &entry[key];
            }
            assert_eq!(entry["lajush"]["command"], r"C:\a b\lajush.exe", "{with}");
            assert_eq!(entry["lajush"]["args"][0], "mcp", "{with}");
        }
        assert_eq!(set_entry(&with, path, "lajush", &fields()).unwrap(), with, "a second time changes nothing");
        let without = remove_entry(&with, path, "lajush", keep).unwrap();
        assert_eq!(without, text, "taking it out gives back the text\nwith:\n{with}");
        with
    }

    fn strip(text: &str) -> String {
        text.trim_start_matches('\u{feff}').to_owned()
    }

    #[test]
    fn puts_an_entry_in_and_takes_it_out_unchanged() {
        let with = round_trip("{\n  \"mcpServers\": {\n    \"other\": {\"command\": \"x\"}\n  }\n}\n", &["mcpServers"]);
        assert!(with.contains("{\n    \"lajush\": {\"command\": "), "{with}");
        round_trip("{\n  \"theme\": \"dark\"\n}\n", &["mcpServers"]);
        round_trip("{}", &["mcpServers"]);
        round_trip("{\"mcpServers\": {}}", &["mcpServers"]);
        round_trip("{\n  \"mcpServers\": {}\n}\n", &["mcpServers"]);
        round_trip("{\"a\":1,\"mcpServers\":{\"o\":{}}}", &["mcpServers"]);
        round_trip("\u{feff}{\r\n\t\"mcpServers\": {\r\n\t\t\"o\": {}\r\n\t}\r\n}\r\n", &["mcpServers"]);
        round_trip("{\n  \"mcp\": {\"enabled\": true}\n}\n", &["mcp", "servers"]);
        round_trip("{\n  \"x\": 1\n}\n", &["mcp", "servers"]);
    }

    #[test]
    fn keeps_comments_and_trailing_commas() {
        let text = "{\n  // servers\n  \"mcpServers\": {\n    /* one */ \"o\": {\"command\": \"x\",},\n  },\n}\n";
        let with = round_trip(text, &["mcpServers"]);
        assert!(with.contains("\"lajush\"") && with.contains("// servers") && with.contains("/* one */"), "{with}");
    }

    #[test]
    fn changes_only_the_top_level_member_of_that_name() {
        let text =
            "{\n  \"projects\": {\n    \"D:/p\": {\"mcpServers\": {\"lajush\": {\"command\": \"old\"}}}\n  },\n  \"mcpServers\": {}\n}\n";
        let with = round_trip(text, &["mcpServers"]);
        assert!(with.contains("{\"mcpServers\": {\"lajush\": {\"command\": \"old\"}}}"), "{with}");
    }

    #[test]
    fn updates_only_the_fields_it_owns() {
        let text = "{\"mcpServers\": {\"lajush\": {\"command\": \"old.exe\", \"env\": {\"LAJUSH_MAX_CALLS\": \"4\"}}}}";
        let with = set_entry(text, &["mcpServers"], "lajush", &fields()).unwrap();
        let value: serde_json::Value = serde_json::from_str(&with).unwrap();
        let entry = &value["mcpServers"]["lajush"];
        assert_eq!(entry["command"], r"C:\a b\lajush.exe");
        assert_eq!(entry["args"], serde_json::json!(["mcp"]));
        assert_eq!(entry["env"]["LAJUSH_MAX_CALLS"], "4", "{with}");
        // The same fields laid out differently are already right.
        let spaced = "{\"mcpServers\": {\"lajush\": {\"command\" : \"C:\\\\a b\\\\lajush.exe\", \"args\": [ \"mcp\" ]}}}";
        assert_eq!(set_entry(spaced, &["mcpServers"], "lajush", &fields()).unwrap(), spaced);
    }

    #[test]
    fn takes_out_an_entry_wherever_it_is() {
        let text = "{\"mcpServers\": {\"a\": 1, \"lajush\": {}, \"b\": 2}}";
        assert_eq!(remove_entry(text, &["mcpServers"], "lajush", 0).unwrap(), "{\"mcpServers\": {\"a\": 1, \"b\": 2}}");
        let last = "{\"mcpServers\": {\"a\": 1, \"lajush\": {}}}";
        assert_eq!(remove_entry(last, &["mcpServers"], "lajush", 0).unwrap(), "{\"mcpServers\": {\"a\": 1}}");
        // An emptied object goes unless kept; the top object stays.
        let only = "{\"x\": 1, \"mcpServers\": {\"lajush\": {}}}";
        assert_eq!(remove_entry(only, &["mcpServers"], "lajush", 0).unwrap(), "{\"x\": 1}");
        assert_eq!(remove_entry(only, &["mcpServers"], "lajush", 1).unwrap(), "{\"x\": 1, \"mcpServers\": {}}");
        assert_eq!(remove_entry("{\"mcpServers\": {\"lajush\": {}}}", &["mcpServers"], "lajush", 0).unwrap(), "{}");
        assert_eq!(remove_entry(text, &["nothing"], "lajush", 0).unwrap(), text);
        assert!(remove_entry("{\"mcpServers\": {\"lajush\": 1, \"lajush\": 2}}", &["mcpServers"], "lajush", 0).is_err());
    }

    #[test]
    fn tells_an_empty_object() {
        assert!(is_empty("{ /* nothing */ }").unwrap());
        assert!(!is_empty("{\"a\": 1}").unwrap());
        assert_eq!(depth_present("{\"mcp\": {}}", &["mcp", "servers"]).unwrap(), 1);
        assert!(check("{\"a\": [1, 2,],}").is_ok());
    }

    #[test]
    fn refuses_what_it_cannot_edit_safely() {
        for bad in [
            "{\"mcpServers\": ",
            "{\"mcpServers\": {}} x",
            "[]",
            "{\"a\": 1 \"b\": 2}",
            "{\"a\": tru}",
            "{/* open",
            "{\"a\": \"\\x\"}",
            "{\"mcpServers\": null}",
            "{\"mcpServers\": []}",
            "{\"mcpServers\": {}, \"mcpServers\": {}}",
            "{\"mcpServers\": {\"lajush\": {}, \"lajush\": {}}}",
            "{\"mcpServers\": {\"lajush\": \"x\"}}",
        ] {
            assert!(set_entry(bad, &["mcpServers"], "lajush", &fields()).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_strings_with_escapes_and_braces() {
        let text = "{\"a\": \"}{\\\"\\u00e9\\ud83d\\ude00\", \"m\\u0063pServers\": {}}";
        let with = set_entry(text, &["mcpServers"], "lajush", &fields()).unwrap();
        assert!(with.starts_with("{\"a\": \"}{\\\"\\u00e9\\ud83d\\ude00\", \"m\\u0063pServers\": {\n"), "{with}");
    }
}
