//! Edits one table of a TOML file in place, keeping every byte it does not
//! change.
//!
//! `lajush install` adds a `[mcp_servers.lajush]` table to the TOML file a
//! client keeps its settings in, and `lajush uninstall` takes it out; the
//! rest of the file stays byte for byte. This is not a TOML parser: it reads
//! lines, knows which ones are table headers (outside multi-line strings),
//! and refuses a file where the table could be defined some other way.

/// Makes table `table` hold `fields` (each a key and its value as TOML text):
/// a value already there for one of those keys is replaced, a missing one is
/// added, and anything else in the table stays. A missing table is added at
/// the end of the file. Returns the new text, which is `text` itself when
/// nothing needed to change.
pub fn set_table(text: &str, _table: &[&str], _fields: &[(&str, String)]) -> Result<String, String> {
    Ok(text.to_owned())
}

/// Takes out table `table` and the tables below it. If what was taken out
/// ran to the end of the file, the blank line [`set_table`] put before a
/// table it added goes too. Returns the new text, which is `text` itself
/// when the table is not there.
pub fn remove_table(text: &str, _table: &[&str]) -> Result<String, String> {
    Ok(text.to_owned())
}

/// `s` as a TOML basic string.
pub fn string(_s: &str) -> String {
    String::new()
}

/// Checks that `text` reads as lines this module understands.
pub fn check(_text: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &[&str] = &["mcp_servers", "lajush"];

    fn fields() -> Vec<(&'static str, String)> {
        vec![("command", string(r"C:\it's here\lajush.exe")), ("args", r#"["mcp"]"#.to_owned())]
    }

    fn round_trip(text: &str) -> String {
        let with = set_table(text, TABLE, &fields()).unwrap();
        assert_eq!(set_table(&with, TABLE, &fields()).unwrap(), with, "a second time changes nothing");
        assert_eq!(remove_table(&with, TABLE).unwrap(), text, "taking it out gives back the text\nwith:\n{with}");
        with
    }

    #[test]
    fn adds_a_table_and_takes_it_out_unchanged() {
        let with = round_trip("model = \"x\"\n\n[mcp_servers.other]\ncommand = \"npx\"\n");
        assert!(
            with.ends_with("command = \"npx\"\n\n[mcp_servers.lajush]\ncommand = \"C:\\\\it's here\\\\lajush.exe\"\nargs = [\"mcp\"]\n"),
            "{with}"
        );
        assert_eq!(round_trip(""), "[mcp_servers.lajush]\ncommand = \"C:\\\\it's here\\\\lajush.exe\"\nargs = [\"mcp\"]\n");
        round_trip("a = 1\r\n[b]\r\nc = 2\r\n");
        round_trip("\u{feff}[mcp_servers]\nother = { command = \"x\" }\n\n");
        round_trip("s = '''\n[mcp_servers.lajush]\n'''\n");
        round_trip("[mcp_servers.other]\nargs = [\n  \"-y\", # first\n  \"[x]\",\n]\nenv = { A = \"}\" }\n");
    }

    #[test]
    fn updates_only_the_keys_it_owns() {
        let text = "[mcp_servers.lajush]\ncommand = \"old.exe\" # mine\nenv = { LAJUSH_MAX_CALLS = \"4\" }\n\n[other]\nx = 1\n";
        let with = set_table(text, TABLE, &fields()).unwrap();
        assert_eq!(
            with,
            "[mcp_servers.lajush]\nargs = [\"mcp\"]\ncommand = \"C:\\\\it's here\\\\lajush.exe\"\nenv = { LAJUSH_MAX_CALLS = \"4\" }\n\n[other]\nx = 1\n"
        );
        assert_eq!(set_table(&with, TABLE, &fields()).unwrap(), with);
        // Taking it out takes the whole table, and only it.
        assert_eq!(remove_table(&with, TABLE).unwrap(), "[other]\nx = 1\n");
    }

    #[test]
    fn knows_quoted_and_spaced_headers_name_the_same_table() {
        let text = "[ mcp_servers . \"lajush\" ]\ncommand = \"x\"\n[mcp_servers.lajush.env]\nA = \"1\"\n";
        let with = set_table(text, TABLE, &fields()).unwrap();
        assert!(with.starts_with("[ mcp_servers . \"lajush\" ]\nargs = [\"mcp\"]\ncommand = \"C:"), "{with}");
        assert_eq!(remove_table(&with, TABLE).unwrap(), "");
    }

    #[test]
    fn refuses_what_it_cannot_edit_safely() {
        for bad in [
            "mcp_servers = { lajush = { command = \"x\" } }\n",
            "mcp_servers.lajush.command = \"x\"\n",
            "[mcp_servers]\nlajush = { command = \"x\" }\n",
            "[mcp_servers]\nlajush.command = \"x\"\n",
            "[[mcp_servers]]\nx = 1\n",
            "[mcp_servers.lajush]\n[mcp_servers.\"lajush\"]\n",
            "[mcp_servers.lajush]\nargs = [\n  \"mcp\",\n]\n",
            "[broken\n",
            "just words\n",
            "a = [\n  1,\n",
            "s = '''\nopen\n",
        ] {
            assert!(set_table(bad, TABLE, &fields()).is_err(), "{bad}");
        }
    }

    #[test]
    fn checks_the_whole_file() {
        assert!(check("[a]\nb = [\n  1,\n]\n").is_ok());
        assert!(check("b = { c = 1\n").is_err());
    }

    #[test]
    fn writes_basic_strings() {
        assert_eq!(string(r#"C:\a "b"\c"#), r#""C:\\a \"b\"\\c""#);
        assert_eq!(string("\u{1}"), "\"\\u0001\"");
    }
}
