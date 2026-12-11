//! End-to-end checks of `lajush install` and `lajush uninstall`, each run in
//! a made-up profile folder (USERPROFILE and APPDATA, or HOME, point into a fresh
//! directory), never the real one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const EXE: &str = env!("CARGO_BIN_EXE_lajush");

/// Puts this build's program at `to`. On Unix a hard link, not a copy: a
/// copy just written may not run yet ("Text file busy") while another test
/// thread's fork still holds it open for writing.
fn copy_program(to: &Path) {
    #[cfg(windows)]
    std::fs::copy(EXE, to).unwrap();
    #[cfg(unix)]
    std::fs::hard_link(EXE, to).unwrap();
}

/// lajush's longest command timeout, in seconds: the clients' tool limits are
/// set to it so lajush's own timeout is what ends a call.
const DAY: u64 = 24 * 60 * 60;

/// Variables that move a client's folder; unset unless a test sets them.
const MOVERS: [&str; 6] = ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "GROK_HOME", "PI_CONFIG_DIR", "PI_CODING_AGENT_DIR", "XDG_CONFIG_HOME"];

/// A fresh, empty profile folder for one test. It is under the build folder,
/// not the system temporary folder, whose path may hold 8.3 short names that
/// would not match the path lajush finds itself at.
fn profile(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("install_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The folder the clients' APPDATA settings are under: `%APPDATA%` on
/// Windows, `~/.config` on Unix.
fn appdata(home: &Path) -> PathBuf {
    if cfg!(windows) { home.join("AppData").join("Roaming") } else { home.join(".config") }
}

/// The variable naming the profile folder.
const PROFILE_VAR: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// This system's name for a program called `stem`: `lajush.exe`, `lajush`.
fn program(stem: &str) -> String {
    format!("{stem}{}", std::env::consts::EXE_SUFFIX)
}

/// Makes `link` a symbolic link to the file `real`.
fn link_file(real: &Path, link: &Path) {
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(real, link).expect("make a file link (the CI runner may make links)");
    #[cfg(unix)]
    std::os::unix::fs::symlink(real, link).expect("make a file link");
}

fn command(exe: &Path, home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(exe);
    cmd.args(args).env("USERPROFILE", home).env("APPDATA", appdata(home)).env("HOME", home);
    for name in MOVERS {
        cmd.env_remove(name);
    }
    cmd
}

fn run(home: &Path, args: &[&str]) -> Output {
    command(Path::new(EXE), home, args).output().expect("run lajush")
}

fn text(out: &[u8]) -> String {
    String::from_utf8_lossy(out).into_owned()
}

/// The folders that show each client is installed, from the profile folder.
fn marks(home: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("claude-code", home.join(".claude")),
        ("claude-desktop", appdata(home).join("Claude")),
        ("cursor", home.join(".cursor")),
        ("devin", appdata(home).join("devin")),
        ("antigravity", home.join(".gemini").join("antigravity")),
        ("zcode", home.join(".zcode")),
        ("omp", home.join(".omp")),
        ("pi", home.join(".pi")),
        ("codex", home.join(".codex")),
        ("grok", home.join(".grok")),
        ("opencode", home.join(".config").join("opencode")),
    ]
}

fn mark(home: &Path, ids: &[&str]) {
    for (id, dir) in marks(home) {
        if ids.contains(&id) {
            std::fs::create_dir_all(dir).unwrap();
        }
    }
}

fn json_at(file: &Path) -> Value {
    let raw = std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    serde_json::from_str(raw.trim_start_matches('\u{feff}')).unwrap_or_else(|e| panic!("{}: {e}\n{raw}", file.display()))
}

/// `s` as a TOML basic string, for a path.
fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn toml_table(exe: &str) -> String {
    format!("[mcp_servers.lajush]\ncommand = {}\nargs = [\"mcp\"]\ntool_timeout_sec = {DAY}\n", toml_string(exe))
}

/// Every file under `dir`, with its bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.insert(path.clone(), Vec::new());
                todo.push(path);
            } else {
                files.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

fn backup(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".lajush-backup");
    PathBuf::from(name)
}

#[test]
fn installs_in_every_client_found_and_makes_no_client_folder() {
    let home = profile("every");
    mark(&home, &marks(&home).iter().map(|(id, _)| *id).collect::<Vec<_>>());
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    let stdio = json!({"type": "stdio", "command": EXE, "args": ["mcp"]});
    let plain = json!({"command": EXE, "args": ["mcp"]});
    let roaming = appdata(&home);
    assert_eq!(json_at(&home.join(".claude.json"))["mcpServers"]["lajush"], stdio);
    assert_eq!(json_at(&roaming.join("Claude").join("claude_desktop_config.json"))["mcpServers"]["lajush"], plain);
    assert_eq!(json_at(&home.join(".cursor").join("mcp.json"))["mcpServers"]["lajush"], stdio);
    assert_eq!(json_at(&roaming.join("devin").join("mcp_config.json"))["mcpServers"]["lajush"], plain);
    assert_eq!(
        json_at(&home.join(".gemini").join("config").join("mcp_config.json"))["mcpServers"]["lajush"],
        json!({"command": EXE, "args": ["mcp"], "timeoutSeconds": DAY})
    );
    assert_eq!(json_at(&home.join(".zcode").join("cli").join("config.json"))["mcp"]["servers"]["lajush"], plain);
    assert_eq!(
        json_at(&home.join(".omp").join("agent").join("mcp.json"))["mcpServers"]["lajush"],
        json!({"type": "stdio", "command": EXE, "args": ["mcp"], "timeout": DAY * 1000})
    );
    assert_eq!(
        json_at(&home.join(".pi").join("agent").join("mcp.json"))["mcpServers"]["lajush"],
        json!({"command": EXE, "args": ["mcp"], "timeout": DAY})
    );
    assert_eq!(std::fs::read_to_string(home.join(".codex").join("config.toml")).unwrap(), toml_table(EXE));
    assert_eq!(std::fs::read_to_string(home.join(".grok").join("config.toml")).unwrap(), toml_table(EXE));
    assert_eq!(json_at(&opencode(&home).join("opencode.json"))["mcp"]["lajush"], opencode_entry(EXE));

    // Where no client is installed, nothing is made.
    let bare = profile("bare");
    let out = run(&bare, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(tree(&bare).is_empty(), "{:?}", tree(&bare).keys().collect::<Vec<_>>());
}

#[test]
fn installing_twice_changes_nothing_and_uninstall_gives_back_every_byte() {
    let home = profile("round");
    mark(&home, &["claude-code", "cursor", "codex", "grok", "zcode"]);
    let files = [
        (
            home.join(".claude.json"),
            "{\r\n  \"projects\": {\r\n    \"D:/p\": {\"mcpServers\": {\"lajush\": {\"command\": \"old\"}}}\r\n  },\r\n  \"mcpServers\": {\r\n    \"other\": {\"command\": \"x\"}\r\n  }\r\n}\r\n",
        ),
        (home.join(".cursor").join("mcp.json"), "\u{feff}{\n  // mine\n  \"mcpServers\": {\n    \"o\": {\"command\": \"x\",},\n  },\n}\n"),
        (home.join(".codex").join("config.toml"), "model = \"m\"\r\n\r\n[mcp_servers.o]\r\nargs = [\r\n  \"-y\",\r\n]\r\n"),
        (home.join(".zcode").join("cli").join("config.json"), "{\"mcp\": {\"servers\": {}}}"),
    ];
    std::fs::create_dir_all(home.join(".zcode").join("cli")).unwrap();
    for (file, body) in &files {
        std::fs::write(file, body).unwrap();
    }
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    let installed = tree(&home);
    for (file, body) in &files {
        assert_eq!(std::fs::read(backup(file)).unwrap(), body.as_bytes(), "{} keeps a backup", file.display());
    }
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(tree(&home), installed, "a second install changes nothing");
    assert!(text(&out.stdout).contains("already"), "{}", text(&out.stdout));

    let out = run(&home, &["uninstall"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    for (file, body) in &files {
        assert_eq!(text(&std::fs::read(file).unwrap()), *body, "{} comes back byte for byte", file.display());
        assert!(!backup(file).exists(), "{}: the backup goes once the file is as it was", file.display());
    }
    // A file install made is gone again.
    assert!(!home.join(".grok").join("config.toml").exists());
    let out = run(&home, &["uninstall"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("not in"), "{}", text(&out.stdout));
}

#[test]
fn a_file_it_cannot_read_is_left_alone_and_the_rest_still_install() {
    let home = profile("broken");
    mark(&home, &["cursor", "codex"]);
    let cursor = home.join(".cursor").join("mcp.json");
    std::fs::write(&cursor, "{\"mcpServers\": ").unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("cursor") && err.contains("mcp.json"), "{err}");
    assert_eq!(std::fs::read(&cursor).unwrap(), b"{\"mcpServers\": ");
    assert!(!backup(&cursor).exists());
    assert_eq!(std::fs::read_to_string(home.join(".codex").join("config.toml")).unwrap(), toml_table(EXE));
}

#[test]
fn a_dry_run_writes_nothing() {
    let home = profile("dry");
    mark(&home, &["cursor", "codex", "claude-code"]);
    std::fs::write(home.join(".cursor").join("mcp.json"), "{}").unwrap();
    let before = tree(&home);
    let out = run(&home, &["install", "--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("would add"), "{}", text(&out.stdout));
    assert_eq!(tree(&home), before);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    let after = tree(&home);
    let out = run(&home, &["uninstall", "--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("would remove"), "{}", text(&out.stdout));
    assert_eq!(tree(&home), after);
}

#[test]
fn an_old_entry_is_updated_and_keeps_its_settings_and_the_first_backup() {
    let home = profile("update");
    mark(&home, &["cursor", "codex"]);
    let cursor = home.join(".cursor").join("mcp.json");
    let first = "{\"mcpServers\": {\"lajush\": {\"command\": \"old.exe\", \"env\": {\"LAJUSH_MAX_CALLS\": \"2\"}}}}";
    std::fs::write(&cursor, first).unwrap();
    let codex = home.join(".codex").join("config.toml");
    std::fs::write(&codex, "[mcp_servers.lajush]\ncommand = \"old.exe\"\nenv = { LAJUSH_MAX_CALLS = \"2\" }\n").unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("updated"), "{}", text(&out.stdout));
    assert_eq!(
        json_at(&cursor)["mcpServers"]["lajush"],
        json!({"type": "stdio", "command": EXE, "args": ["mcp"], "env": {"LAJUSH_MAX_CALLS": "2"}})
    );
    let toml = std::fs::read_to_string(&codex).unwrap();
    assert!(toml.contains(&format!("command = {}\n", toml_string(EXE))), "{toml}");
    assert!(toml.contains("env = { LAJUSH_MAX_CALLS = \"2\" }\n") && toml.contains("tool_timeout_sec = 86400\n"), "{toml}");
    // Someone points it elsewhere again: install puts it back, and the backup
    // stays the file as it was before lajush first changed it.
    std::fs::write(&cursor, "{\"mcpServers\": {\"lajush\": {\"command\": \"other.exe\"}}}").unwrap();
    assert_eq!(run(&home, &["install", "cursor"]).status.code(), Some(0));
    assert_eq!(json_at(&cursor)["mcpServers"]["lajush"]["command"], EXE);
    assert_eq!(std::fs::read_to_string(backup(&cursor)).unwrap(), first);
}

#[test]
fn only_the_clients_named_and_an_unknown_name_is_a_usage_error() {
    let home = profile("named");
    mark(&home, &["cursor", "codex"]);
    let out = run(&home, &["install", "cursor"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(home.join(".cursor").join("mcp.json").exists());
    assert!(!home.join(".codex").join("config.toml").exists());

    let out = run(&home, &["install", "nosuch"]);
    assert_eq!(out.status.code(), Some(2));
    let err = text(&out.stderr);
    assert!(err.contains("nosuch") && err.contains("codex") && err.contains("cursor"), "{err}");

    // A client named but not installed here: an error, and its folder is not made.
    let out = run(&home, &["install", "grok"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("grok"), "{}", text(&out.stderr));
    assert!(!home.join(".grok").exists());
}

#[test]
fn a_path_with_a_space_and_an_apostrophe_is_written_so_clients_read_it_back() {
    let home = profile("quote");
    mark(&home, &["cursor", "codex"]);
    let dir = home.join("it's a dir");
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join(program("lajush"));
    copy_program(&exe);
    let out = command(&exe, &home, &["install"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let exe = exe.to_str().unwrap();
    assert_eq!(json_at(&home.join(".cursor").join("mcp.json"))["mcpServers"]["lajush"]["command"], exe);
    assert_eq!(std::fs::read_to_string(home.join(".codex").join("config.toml")).unwrap(), toml_table(exe));
}

#[test]
fn folders_moved_by_their_variables_are_followed() {
    let home = profile("moved");
    let claude = home.join("cc");
    let codex = home.join("cx");
    let grok = home.join("gk");
    for dir in [&claude, &codex, &grok] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let out = command(Path::new(EXE), &home, &["install"])
        .env("CLAUDE_CONFIG_DIR", &claude)
        .env("CODEX_HOME", &codex)
        .env("GROK_HOME", &grok)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(json_at(&claude.join(".claude.json"))["mcpServers"]["lajush"]["command"], EXE);
    assert!(!home.join(".claude.json").exists());
    assert_eq!(std::fs::read_to_string(codex.join("config.toml")).unwrap(), toml_table(EXE));
    assert_eq!(std::fs::read_to_string(grok.join("config.toml")).unwrap(), toml_table(EXE));
}

#[test]
fn omp_and_pi_are_left_alone_when_their_folder_is_moved() {
    let home = profile("pidir");
    mark(&home, &["omp", "pi"]);
    let out = command(Path::new(EXE), &home, &["install"]).env("PI_CODING_AGENT_DIR", home.join("elsewhere")).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("omp: skipped") && said.contains("pi: skipped") && said.contains("PI_CODING_AGENT_DIR"), "{said}");
    assert!(!home.join(".omp").join("agent").exists() && !home.join(".pi").join("agent").exists());
}

#[test]
fn without_a_profile_folder_it_stops() {
    let home = profile("noprofile");
    let out = command(Path::new(EXE), &home, &["install"]).env_remove(PROFILE_VAR).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains(PROFILE_VAR), "{}", text(&out.stderr));
}

#[test]
fn a_settings_file_that_is_a_link_is_left_alone() {
    let home = profile("link");
    mark(&home, &["cursor", "codex"]);
    let real = home.join("dotfiles").join("mcp.json");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, "{}").unwrap();
    let link = home.join(".cursor").join("mcp.json");
    link_file(&real, &link);
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("cursor") && err.contains("link"), "{err}");
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link is still a link");
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "{}");
    assert_eq!(std::fs::read_to_string(home.join(".codex").join("config.toml")).unwrap(), toml_table(EXE));
}

const START: &str = "<!-- lajush:start -->";

/// The rule lajush adds, between its markers, as a file ends with it.
fn has_rule(file: &Path) -> bool {
    std::fs::read_to_string(file)
        .is_ok_and(|t| t.contains(START) && t.contains("run_batch") && t.trim_end().ends_with("<!-- lajush:end -->"))
}

#[test]
fn adds_the_rule_where_each_client_reads_it_and_uninstall_takes_it_out() {
    let home = profile("rules");
    mark(&home, &["claude-code", "codex", "devin", "grok", "antigravity", "cursor"]);
    let codex = home.join(".codex").join("AGENTS.md");
    std::fs::write(&codex, "# Mine\n").unwrap();
    let devin = appdata(&home).join("devin").join("AGENTS.md");
    std::fs::write(&devin, "no line end").unwrap();
    let made = [
        home.join(".claude").join("rules").join("lajush.md"),
        home.join(".grok").join("AGENTS.md"),
        home.join(".gemini").join("config").join("AGENTS.md"),
    ];
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    for file in made.iter().chain([&codex, &devin]) {
        assert!(has_rule(file), "{} has the rule", file.display());
    }
    assert!(std::fs::read_to_string(&codex).unwrap().starts_with(&format!("# Mine\n\n{START}\n")));
    assert!(!home.join(".cursor").join("rules").exists(), "cursor keeps rules in its settings, not a file");
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));

    let out = run(&home, &["uninstall"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(std::fs::read_to_string(&codex).unwrap(), "# Mine\n");
    assert_eq!(std::fs::read_to_string(&devin).unwrap(), "no line end");
    for file in &made {
        assert!(!file.exists(), "{} was made by install and goes again", file.display());
    }
}

#[test]
fn the_rule_waits_for_the_server_entry() {
    let home = profile("rulewait");
    mark(&home, &["codex", "devin"]);
    std::fs::write(home.join(".codex").join("config.toml"), "a = [\n").unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!home.join(".codex").join("AGENTS.md").exists(), "no rule without the server it names");
    assert!(has_rule(&appdata(&home).join("devin").join("AGENTS.md")), "a client whose server entry went in gets the rule");
}

#[test]
fn uninstall_takes_the_rule_out_even_when_the_server_file_cannot_be_edited() {
    let home = profile("ruleout");
    mark(&home, &["codex"]);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    let rule = home.join(".codex").join("AGENTS.md");
    assert!(has_rule(&rule));
    std::fs::write(home.join(".codex").join("config.toml"), "a = [\n").unwrap();
    let out = run(&home, &["uninstall"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!rule.exists(), "{}", text(&out.stdout));
}

#[test]
fn a_rules_file_that_is_a_link_is_left_alone() {
    let home = profile("rulelink");
    mark(&home, &["grok"]);
    let real = home.join("dotfiles").join("AGENTS.md");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, "# Mine\n").unwrap();
    let link = home.join(".grok").join("AGENTS.md");
    link_file(&real, &link);
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("link"), "{}", text(&out.stderr));
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "# Mine\n");
    assert_eq!(std::fs::read_to_string(home.join(".grok").join("config.toml")).unwrap(), toml_table(EXE));
}

#[test]
fn the_rule_is_left_out_where_its_folder_is_not_known() {
    let home = profile("rulemoved");
    let claude = home.join("cc");
    let grok = home.join("gk");
    let codex = home.join("cx");
    for dir in [&claude, &grok, &codex] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let out = command(Path::new(EXE), &home, &["install"])
        .env("CLAUDE_CONFIG_DIR", &claude)
        .env("GROK_HOME", &grok)
        .env("CODEX_HOME", &codex)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("CLAUDE_CONFIG_DIR") && said.contains("GROK_HOME"), "{said}");
    assert!(!claude.join("rules").exists() && !home.join(".claude").exists());
    assert!(!grok.join("AGENTS.md").exists() && !home.join(".grok").exists());
    // Codex documents that it reads AGENTS.md from CODEX_HOME.
    assert!(has_rule(&codex.join("AGENTS.md")));

    // Found only by its settings file, the client's folder is not made for a rule.
    let bare = profile("ruleclaudefile");
    std::fs::write(bare.join(".claude.json"), "{}").unwrap();
    let out = run(&bare, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(!bare.join(".claude").exists());
}

#[test]
fn codex_says_when_an_override_file_hides_the_rule() {
    let home = profile("override");
    mark(&home, &["codex"]);
    std::fs::write(home.join(".codex").join("AGENTS.override.md"), "# Override\n").unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(has_rule(&home.join(".codex").join("AGENTS.md")));
    assert!(text(&out.stdout).contains("AGENTS.override.md"), "{}", text(&out.stdout));
}

/// The group lajush's hook puts in Claude Code's `PreToolUse` list.
fn claude_hook(exe: &str) -> Value {
    json!({"matcher": "Bash|PowerShell", "hooks": [{"type": "command", "command": exe, "args": ["hook", "claude-code"]}]})
}

fn claude_settings(home: &Path) -> PathBuf {
    home.join(".claude").join("settings.json")
}

#[test]
fn the_claude_code_hook_goes_in_beside_its_readers_in_one_run_and_comes_out_byte_for_byte() {
    let home = profile("hookcc");
    mark(&home, &["claude-code", "cursor", "devin", "grok"]);
    let settings = claude_settings(&home);
    let mine = "{\r\n  \"hooks\": {\r\n    \"PreToolUse\": [\r\n      {\"matcher\": \"Edit\", \"hooks\": [{\"type\": \"command\", \"command\": \"x\"}]}\r\n    ]\r\n  }\r\n}\r\n";
    std::fs::write(&settings, mine).unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    let groups = json_at(&settings)["hooks"]["PreToolUse"].clone();
    assert_eq!(groups[0], claude_hook(EXE), "{groups}");
    assert_eq!(groups[1]["matcher"], "Edit", "the user's own hook stays");
    assert!(text(&out.stdout).contains("hook"), "{}", text(&out.stdout));
    // Claude Code's own shell tools are taken out of its tool list too.
    assert_eq!(json_at(&settings)["permissions"]["deny"], json!(["Bash", "PowerShell"]));
    assert!(text(&out.stdout).contains("denial of Bash"), "{}", text(&out.stdout));
    // What the entry runs is `lajush hook` for this client, which denies the call.
    let entry = &groups[0]["hooks"][0];
    let args: Vec<&str> = entry["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    let denied = Command::new(entry["command"].as_str().unwrap()).args(&args).stdin(std::process::Stdio::null()).output().unwrap();
    assert_eq!(denied.status.code(), Some(2), "{}", text(&denied.stderr));
    let installed = tree(&home);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert_eq!(tree(&home), installed, "a second install changes nothing");

    let out = run(&home, &["uninstall"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), mine);
    assert!(!backup(&settings).exists());
}

/// A denial the user had before install is theirs: uninstall leaves it, and
/// takes out only the one lajush added.
#[test]
fn uninstall_leaves_a_denial_the_user_had() {
    let home = profile("denymine");
    mark(&home, &["claude-code"]);
    let settings = claude_settings(&home);
    let mine = "{\n  \"permissions\": {\n    \"deny\": [\"Bash\", \"WebFetch\"]\n  }\n}\n";
    std::fs::write(&settings, mine).unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    let deny = json_at(&settings)["permissions"]["deny"].clone();
    assert_eq!(deny.as_array().unwrap().iter().filter(|v| *v == "Bash").count(), 1, "{deny}");
    assert!(deny.as_array().unwrap().contains(&json!("PowerShell")), "{deny}");
    let out = run(&home, &["uninstall"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), mine);
}

#[test]
fn a_hook_that_cannot_be_taken_out_keeps_the_servers_of_every_client_that_reads_it() {
    let home = profile("hookstuck");
    mark(&home, &["claude-code", "cursor"]);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    let settings = claude_settings(&home);
    let real = home.join("dotfiles").join("settings.json");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::copy(&settings, &real).unwrap();
    std::fs::remove_file(&settings).unwrap();
    link_file(&real, &settings);
    let out = run(&home, &["uninstall"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(json_at(&home.join(".claude.json"))["mcpServers"]["lajush"]["command"], EXE, "claude-code keeps its server beside its hook");
    assert_eq!(json_at(&home.join(".cursor").join("mcp.json"))["mcpServers"]["lajush"]["command"], EXE, "cursor reads that hook too");
}

#[test]
fn the_hook_waits_until_every_client_that_reads_its_file_has_the_server() {
    let home = profile("hookwait");
    mark(&home, &["claude-code", "grok"]);
    let grok = home.join(".grok").join("config.toml");
    std::fs::write(&grok, "a = [\n").unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!claude_settings(&home).exists(), "no hook while grok, which reads it, has no lajush server");
    let said = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert!(said.contains("hook left out") && said.contains("grok"), "{said}");

    // Control: with grok's file fixed, one more run puts the hook in.
    std::fs::remove_file(&grok).unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(json_at(&claude_settings(&home))["hooks"]["PreToolUse"][0], claude_hook(EXE));
}

#[test]
fn a_client_that_reads_the_hook_keeps_its_server_until_the_hook_is_out() {
    let home = profile("hookreader");
    mark(&home, &["claude-code", "cursor"]);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    let cursor = home.join(".cursor").join("mcp.json");
    let out = run(&home, &["uninstall", "cursor"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("settings.json") && err.contains("uninstall claude-code cursor"), "{err}");
    assert_eq!(json_at(&cursor)["mcpServers"]["lajush"]["command"], EXE, "cursor keeps its server");

    // A reader that lost its server some other way is named, not passed over.
    std::fs::remove_file(&cursor).unwrap();
    let out = run(&home, &["install", "claude-code"]);
    let said = text(&out.stdout);
    assert!(said.contains("cursor") && said.contains("no shell"), "{said}");
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));

    let out = run(&home, &["uninstall", "cursor", "claude-code"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(!cursor.exists() && !claude_settings(&home).exists());
}

#[test]
fn a_dry_run_counts_the_servers_it_would_add_and_writes_no_hook() {
    let home = profile("hookdry");
    mark(&home, &["claude-code", "grok"]);
    let before = tree(&home);
    let out = run(&home, &["install", "--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("would add the lajush hook"), "{}", text(&out.stdout));
    assert_eq!(tree(&home), before);
}

#[test]
fn a_hook_from_lajush_in_another_folder_is_replaced_not_doubled() {
    let home = profile("hookold");
    mark(&home, &["claude-code"]);
    let old_place = if cfg!(windows) { "D:\\old place\\LAJUSH.EXE" } else { "/old place/lajush" };
    let old = json!({"hooks": {"PreToolUse": [claude_hook(old_place)]}});
    std::fs::write(claude_settings(&home), old.to_string()).unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(json_at(&claude_settings(&home))["hooks"]["PreToolUse"], json!([claude_hook(EXE)]));
}

#[test]
fn a_renamed_copy_adds_no_hook_that_uninstall_could_not_find() {
    let home = profile("hookrenamed");
    mark(&home, &["claude-code"]);
    let exe = home.join(program("lajush (1)"));
    copy_program(&exe);
    let out = command(&exe, &home, &["install"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(!claude_settings(&home).exists(), "no hook from a copy named otherwise");
    let said = text(&out.stdout);
    assert!(said.contains("hook left out") && said.contains(&program("lajush")), "{said}");
}

#[test]
fn the_claude_code_hook_is_left_out_when_its_folder_is_moved() {
    let home = profile("hookmoved");
    let claude = home.join("cc");
    std::fs::create_dir_all(&claude).unwrap();
    let out = command(Path::new(EXE), &home, &["install"]).env("CLAUDE_CONFIG_DIR", &claude).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("hook left out"), "{}", text(&out.stdout));
    assert!(!claude.join("settings.json").exists() && !home.join(".claude").exists());
}

fn cursor_hooks(home: &Path) -> PathBuf {
    home.join(".cursor").join("hooks.json")
}

/// The command line a hook gets for `exe`, as written for a shell.
fn hook_line(exe: &str, client: &str) -> String {
    format!("{} hook {client}", exe.replace('\\', "/"))
}

#[test]
fn the_cursor_hook_goes_in_and_comes_out_byte_for_byte_with_or_without_a_file() {
    // No file: lajush makes one, with version 1, and takes it away again.
    let home = profile("hookcursor");
    mark(&home, &["cursor"]);
    let before = tree(&home);
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    let v = json_at(&cursor_hooks(&home));
    assert_eq!(v["version"], 1, "{v}");
    let line = v["hooks"]["beforeShellExecution"][0]["command"].as_str().unwrap().to_owned();
    assert_eq!(line, hook_line(EXE, "cursor"));
    // Run through PowerShell, as Cursor runs hooks on Windows (elsewhere a
    // POSIX shell), the line denies the call.
    #[cfg(windows)]
    let denied = Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &line]).output().unwrap();
    #[cfg(unix)]
    let denied = Command::new("sh").args(["-c", &line]).output().unwrap();
    assert_eq!(denied.status.code(), Some(0), "{}", text(&denied.stderr));
    assert_eq!(serde_json::from_slice::<Value>(&denied.stdout).unwrap()["permission"], "deny");
    let out = run(&home, &["uninstall"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(tree(&home), before, "uninstall takes away the files install made");

    // A file of the user's: its other hooks stay, and its bytes come back.
    let mine = "{\n  \"version\": 1,\n  \"hooks\": {\n    \"afterFileEdit\": [{ \"command\": \"./f.sh\" }]\n  }\n}\n";
    std::fs::write(cursor_hooks(&home), mine).unwrap();
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    let v = json_at(&cursor_hooks(&home));
    assert_eq!(v["hooks"]["beforeShellExecution"][0]["command"], line.as_str());
    assert_eq!(v["hooks"]["afterFileEdit"][0]["command"], "./f.sh");
    let installed = tree(&home);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert_eq!(tree(&home), installed, "a second install changes nothing");
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(cursor_hooks(&home)).unwrap(), mine);
    assert!(!backup(&cursor_hooks(&home)).exists());
}

#[test]
fn the_cursor_hook_is_left_out_of_a_file_that_is_not_version_1() {
    let home = profile("hookcursorversion");
    mark(&home, &["cursor"]);
    for body in ["{\"hooks\": {}}", "{\"version\": 2}"] {
        std::fs::write(cursor_hooks(&home), body).unwrap();
        let out = run(&home, &["install"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let said = text(&out.stdout);
        assert!(said.contains("hook left out") && said.contains("version"), "{said}");
        assert_eq!(std::fs::read_to_string(cursor_hooks(&home)).unwrap(), body);
    }
}

#[test]
fn the_cursor_hook_waits_for_grok_which_reads_its_file() {
    let home = profile("hookcursorgrok");
    mark(&home, &["cursor", "grok"]);
    std::fs::write(home.join(".grok").join("config.toml"), "a = [\n").unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!cursor_hooks(&home).exists());
    assert!(!home.join(".grok").join("hooks").exists(), "no hook beside grok's broken server either");
    let said = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert!(said.contains("hook left out") && said.contains("grok"), "{said}");
}

#[test]
fn a_hook_line_comes_out_from_any_copy_and_goes_in_only_from_a_safe_path() {
    let home = profile("hookpath");
    // The codex and devin rows are characterisation: they passed with their hooks.
    mark(&home, &["cursor", "grok", "codex", "devin", "antigravity"]);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert!(line_hooks(&home).iter().all(|f| f.exists()), "{:?}", line_hooks(&home));
    let spaced = home.join("a b");
    std::fs::create_dir_all(&spaced).unwrap();
    let exe = spaced.join(program("lajush"));
    copy_program(&exe);
    let out = command(&exe, &home, &["uninstall"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(line_hooks(&home).iter().all(|f| !f.exists()), "uninstall from anywhere takes the hooks out");

    // From there install puts the server in but leaves the hook out, saying how to fix it.
    let out = command(&exe, &home, &["install"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(line_hooks(&home).iter().all(|f| !f.exists()));
    let said = text(&out.stdout);
    assert!(said.contains("hook left out") && said.contains("folder"), "{said}");

    // A renamed copy there is told about its name first.
    let renamed = spaced.join(program("lajush (1)"));
    copy_program(&renamed);
    let said = text(&command(&renamed, &home, &["install"]).output().unwrap().stdout);
    assert!(said.contains(&format!("not {}", program("lajush"))), "{said}");
}

#[test]
fn a_refused_uninstall_names_every_hook_the_client_reads() {
    let home = profile("hookholders");
    mark(&home, &["claude-code", "cursor", "grok"]);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert!(claude_settings(&home).exists() && cursor_hooks(&home).exists());
    let out = run(&home, &["uninstall", "grok"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("settings.json") && err.contains("hooks.json") && err.contains("uninstall claude-code cursor grok"), "{err}");
    assert_eq!(run(&home, &["uninstall", "claude-code", "cursor", "grok"]).status.code(), Some(0));
}

fn grok_hook(home: &Path) -> PathBuf {
    home.join(".grok").join("hooks").join("lajush.json")
}

/// Runs a hook command line with no shell and nothing on stdin; its stdout as JSON.
fn run_line(line: &str) -> Value {
    let mut words = line.split(' ');
    let out = Command::new(words.next().unwrap()).args(words).output().unwrap();
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{line}: {e}: {}", text(&out.stdout)))
}

#[test]
fn the_grok_hook_goes_in_its_own_file_and_comes_out_byte_for_byte() {
    // No file: lajush makes one, and takes it away again (its folder stays).
    let home = profile("hookgrok");
    mark(&home, &["grok"]);
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    let group = json_at(&grok_hook(&home))["hooks"]["PreToolUse"][0].clone();
    assert_eq!(group["matcher"], "Bash", "{group}");
    assert_eq!(group["hooks"][0]["type"], "command");
    let line = group["hooks"][0]["command"].as_str().unwrap().to_owned();
    assert_eq!(line, hook_line(EXE, "grok"));
    assert_eq!(run_line(&line)["decision"], "deny");
    let installed = tree(&home);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert_eq!(tree(&home), installed, "a second install changes nothing");
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert!(!grok_hook(&home).exists());
    assert!(home.join(".grok").join("hooks").is_dir(), "the folder install made stays (lajush cannot tell it from one of yours)");

    // A file of that name of the user's: its own group stays, and its bytes come back.
    let mine = "{\n  \"hooks\": {\n    \"PreToolUse\": [\n      {\"matcher\": \"Edit\", \"hooks\": [{\"type\": \"command\", \"command\": \"x\"}]}\n    ]\n  }\n}\n";
    std::fs::write(grok_hook(&home), mine).unwrap();
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    let groups = json_at(&grok_hook(&home))["hooks"]["PreToolUse"].clone();
    assert_eq!(groups[0]["hooks"][0]["command"], line.as_str());
    assert_eq!(groups[1]["matcher"], "Edit");
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(grok_hook(&home)).unwrap(), mine);
    assert!(!backup(&grok_hook(&home)).exists());
}

#[test]
fn the_grok_hook_is_left_out_when_grok_home_is_set() {
    let home = profile("hookgrokhome");
    let grok = home.join("gk");
    std::fs::create_dir_all(&grok).unwrap();
    let out = command(Path::new(EXE), &home, &["install"]).env("GROK_HOME", &grok).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.lines().any(|l| l.contains("hook left out") && l.contains("GROK_HOME")), "{said}");
    assert!(!grok.join("hooks").exists() && !home.join(".grok").exists());
}

fn codex_hooks(dir: &Path) -> PathBuf {
    dir.join("hooks.json")
}

#[test]
fn the_codex_hook_goes_in_hooks_json_and_comes_out_byte_for_byte() {
    let home = profile("hookcodex");
    mark(&home, &["codex"]);
    let codex = home.join(".codex");
    let before = tree(&home);
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("trust") && said.contains("/hooks"), "the user is told to trust it: {said}");
    let group = json_at(&codex_hooks(&codex))["hooks"]["PreToolUse"][0].clone();
    assert_eq!(group["matcher"], "^Bash$", "{group}");
    assert_eq!(group["hooks"][0]["type"], "command");
    let line = group["hooks"][0]["command"].as_str().unwrap().to_owned();
    assert_eq!(line, hook_line(EXE, "codex"));
    assert_eq!(run_line(&line)["hookSpecificOutput"]["permissionDecision"], "deny");
    let installed = tree(&home);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert_eq!(tree(&home), installed, "a second install changes nothing");
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(tree(&home), before, "uninstall takes away the files install made");

    let mine = "{\r\n  \"description\": \"mine\",\r\n  \"hooks\": {\r\n    \"Stop\": []\r\n  }\r\n}\r\n";
    std::fs::write(codex_hooks(&codex), mine).unwrap();
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert_eq!(json_at(&codex_hooks(&codex))["hooks"]["PreToolUse"][0]["hooks"][0]["command"], line.as_str());
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(codex_hooks(&codex)).unwrap(), mine);
    assert!(!backup(&codex_hooks(&codex)).exists());
}

#[test]
fn the_codex_hook_follows_codex_home() {
    let home = profile("hookcodexhome");
    let codex = home.join("cx");
    std::fs::create_dir_all(&codex).unwrap();
    let out = command(Path::new(EXE), &home, &["install"]).env("CODEX_HOME", &codex).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(json_at(&codex_hooks(&codex))["hooks"]["PreToolUse"][0]["hooks"][0]["command"], hook_line(EXE, "codex").as_str());
    assert!(!home.join(".codex").exists());
}

fn devin_config(home: &Path) -> PathBuf {
    appdata(home).join("devin").join("config.json")
}

/// The files the hooks written as a command line go in.
fn line_hooks(home: &Path) -> Vec<PathBuf> {
    vec![cursor_hooks(home), grok_hook(home), codex_hooks(&home.join(".codex")), devin_config(home), antigravity_hooks(home)]
}

#[test]
fn the_devin_hook_goes_in_its_config_and_comes_out_byte_for_byte() {
    let home = profile("hookdevin");
    mark(&home, &["devin"]);
    let before = tree(&home);
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    let group = json_at(&devin_config(&home))["hooks"]["PreToolUse"][0].clone();
    assert_eq!(group["matcher"], "^exec$", "{group}");
    assert_eq!(group["hooks"][0]["type"], "command");
    let line = group["hooks"][0]["command"].as_str().unwrap().to_owned();
    assert_eq!(line, hook_line(EXE, "devin"));
    assert_eq!(run_line(&line)["decision"], "block");
    let installed = tree(&home);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert_eq!(tree(&home), installed, "a second install changes nothing");
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(tree(&home), before, "uninstall takes away the files install made");

    // Devin's settings file holds other settings: they stay, comments included.
    let mine = "{\n  // mine\n  \"theme\": \"dark\",\n  \"hooks\": {\"Stop\": []}\n}\n";
    std::fs::write(devin_config(&home), mine).unwrap();
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    let text_in = std::fs::read_to_string(devin_config(&home)).unwrap();
    assert!(text_in.contains("// mine") && text_in.contains(&line), "{text_in}");
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(devin_config(&home)).unwrap(), mine);
    assert!(!backup(&devin_config(&home)).exists());
}

fn antigravity_hooks(home: &Path) -> PathBuf {
    home.join(".gemini").join("config").join("hooks.json")
}

#[test]
fn the_antigravity_hook_is_a_named_hook_that_comes_out_byte_for_byte() {
    let home = profile("hookag");
    mark(&home, &["antigravity"]);
    // The server's file is in this folder too; uninstall leaves the folder.
    std::fs::create_dir_all(home.join(".gemini").join("config")).unwrap();
    let before = tree(&home);
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    let group = json_at(&antigravity_hooks(&home))["lajush"]["PreToolUse"][0].clone();
    assert_eq!(group["matcher"], "^run_command$", "{group}");
    assert_eq!(group["hooks"][0]["type"], "command");
    let line = group["hooks"][0]["command"].as_str().unwrap().to_owned();
    assert_eq!(line, hook_line(EXE, "antigravity"));
    assert_eq!(run_line(&line)["decision"], "deny");
    let installed = tree(&home);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert_eq!(tree(&home), installed, "a second install changes nothing");
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(tree(&home), before, "uninstall takes away the files install made");

    // The user's own named hooks stay, and the bytes come back.
    let mine = "{\n  \"my-linter\": {\"PostToolUse\": []}\n}\n";
    std::fs::write(antigravity_hooks(&home), mine).unwrap();
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert_eq!(json_at(&antigravity_hooks(&home))["lajush"]["PreToolUse"][0]["hooks"][0]["command"], line.as_str());
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(antigravity_hooks(&home)).unwrap(), mine);
    assert!(!backup(&antigravity_hooks(&home)).exists());

    // A hook found by its name: a copy under another name on a safe path may write it.
    let renamed = home.join(program("lajush-2"));
    copy_program(&renamed);
    let out = command(&renamed, &home, &["install"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let renamed = renamed.to_str().unwrap();
    let got = json_at(&antigravity_hooks(&home))["lajush"]["PreToolUse"][0]["hooks"][0]["command"].clone();
    assert_eq!(got, hook_line(renamed, "antigravity").as_str());
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(antigravity_hooks(&home)).unwrap(), mine);
}

#[test]
fn an_antigravity_hook_turned_off_stays_off() {
    let home = profile("hookagoff");
    mark(&home, &["antigravity"]);
    std::fs::create_dir_all(home.join(".gemini").join("config")).unwrap();
    let off = "{\"lajush\": {\"enabled\": false, \"PreToolUse\": []}}";
    std::fs::write(antigravity_hooks(&home), off).unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("hook left out") && said.contains("enabled"), "{said}");
    assert_eq!(std::fs::read_to_string(antigravity_hooks(&home)).unwrap(), off);
}

#[test]
fn an_antigravity_hook_file_with_comments_or_an_unsafe_path_leaves_the_hook_out() {
    let home = profile("hookagodd");
    mark(&home, &["antigravity"]);
    std::fs::create_dir_all(home.join(".gemini").join("config")).unwrap();
    let mine = "{\n  // mine\n  \"my-linter\": {\"PostToolUse\": []}\n}\n";
    std::fs::write(antigravity_hooks(&home), mine).unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("hook left out") && said.contains("plain JSON"), "{said}");
    assert_eq!(std::fs::read_to_string(antigravity_hooks(&home)).unwrap(), mine);
    assert!(!backup(&antigravity_hooks(&home)).exists());
    std::fs::remove_file(antigravity_hooks(&home)).unwrap();

    // A hook found by its name: a renamed copy is told about its path, not its name.
    let spaced = home.join("a b");
    std::fs::create_dir_all(&spaced).unwrap();
    let renamed = spaced.join(program("lajush (1)"));
    copy_program(&renamed);
    let said = text(&command(&renamed, &home, &["install"]).output().unwrap().stdout);
    assert!(said.contains("hook left out") && said.contains("folder") && !said.contains(&format!("not {}", program("lajush"))), "{said}");
    assert!(!antigravity_hooks(&home).exists());
}

fn zcode_config(home: &Path) -> PathBuf {
    home.join(".zcode").join("cli").join("config.json")
}

#[test]
fn the_zcode_hook_shares_the_servers_file_and_both_come_out_byte_for_byte() {
    let home = profile("hookzcode");
    mark(&home, &["zcode"]);
    std::fs::create_dir_all(zcode_config(&home).parent().unwrap()).unwrap();
    let mine = "{\r\n  \"theme\": \"dark\",\r\n  \"hooks\": {\r\n    \"enabled\": true\r\n  }\r\n}\r\n";
    std::fs::write(zcode_config(&home), mine).unwrap();
    let before = tree(&home);
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("Bash") && said.contains("documentation"), "the unconfirmed matcher is said: {said}");
    let config = json_at(&zcode_config(&home));
    assert!(config["mcp"]["servers"]["lajush"].is_object(), "{config}");
    let group = config["hooks"]["events"]["PreToolUse"][0].clone();
    assert_eq!(group["matcher"], "Bash", "{group}");
    let hook = &group["hooks"][0];
    assert_eq!(hook["type"], "process");
    assert_eq!(hook["enabled"], true);
    assert_eq!(hook["args"], serde_json::json!(["hook", "zcode"]));
    let ran = std::process::Command::new(hook["command"].as_str().unwrap())
        .args(["hook", "zcode"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let decided: Value = serde_json::from_slice(&ran.stdout).unwrap();
    assert_eq!(decided["hookSpecificOutput"]["permissionDecision"], "deny", "{decided}");
    let installed = tree(&home);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert_eq!(tree(&home), installed, "a second install changes nothing");
    let out = run(&home, &["uninstall"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(!said.contains("other changes"), "the hook and server share one copy from before install: {said}");
    assert_eq!(tree(&home), before, "uninstall gives the file back as it was, and takes its copy away");
}

#[test]
fn the_zcode_hook_is_left_out_while_zcode_hooks_are_off() {
    for (name, mine) in [("off", "{\n  \"hooks\": {\"enabled\": false}\n}\n"), ("none", "{\n  \"theme\": \"dark\"\n}\n")] {
        let home = profile(&format!("hookzcode{name}"));
        mark(&home, &["zcode"]);
        std::fs::create_dir_all(zcode_config(&home).parent().unwrap()).unwrap();
        std::fs::write(zcode_config(&home), mine).unwrap();
        let out = run(&home, &["install"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let said = text(&out.stdout);
        assert!(said.contains("hook left out") && said.contains("hooks.enabled"), "{name}: {said}");
        let config = json_at(&zcode_config(&home));
        assert!(config["mcp"]["servers"]["lajush"].is_object() && config["hooks"].get("events").is_none(), "{name}: {config}");
        assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
        assert_eq!(std::fs::read_to_string(zcode_config(&home)).unwrap(), mine, "{name}");
        assert!(!backup(&zcode_config(&home)).exists(), "{name}");
    }
}

#[test]
fn the_zcode_hook_in_a_file_lajush_made_comes_out_with_no_copy_left() {
    let home = profile("hookzcodemade");
    mark(&home, &["zcode"]);
    // With no file there are no hooks turned on: a dry run says so too.
    let out = run(&home, &["install", "--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("hook left out") && said.contains("hooks.enabled"), "dry run: {said}");
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("hook left out") && said.contains("hooks.enabled"), "{said}");

    // The user turns hooks on in the file lajush made, and installs again.
    let mut config = json_at(&zcode_config(&home));
    config["hooks"] = json!({"enabled": true});
    std::fs::write(zcode_config(&home), config.to_string()).unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(json_at(&zcode_config(&home))["hooks"]["events"]["PreToolUse"][0].is_object());
    assert!(!backup(&zcode_config(&home)).exists(), "lajush made the file, so there is nothing to keep a copy of");
    let out = run(&home, &["uninstall"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(!text(&out.stdout).contains("other changes"), "{}", text(&out.stdout));
    assert!(!backup(&zcode_config(&home)).exists());
    assert_eq!(json_at(&zcode_config(&home)), json!({"hooks": {"enabled": true}}));
}

#[test]
fn the_zcode_hook_is_left_out_of_a_config_with_comments() {
    let home = profile("hookzcodecomments");
    mark(&home, &["zcode"]);
    std::fs::create_dir_all(zcode_config(&home).parent().unwrap()).unwrap();
    let mine = "{\n  // mine\n  \"hooks\": {\"enabled\": true}\n}\n";
    std::fs::write(zcode_config(&home), mine).unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("hook left out") && said.contains("plain JSON"), "{said}");
    assert!(!std::fs::read_to_string(zcode_config(&home)).unwrap().contains("PreToolUse"));
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(zcode_config(&home)).unwrap(), mine);
    assert!(!backup(&zcode_config(&home)).exists());
}

fn opencode(home: &Path) -> PathBuf {
    home.join(".config").join("opencode")
}

/// OpenCode's V1 entry, which V2 reads too; its `timeout` covers tool calls.
fn opencode_entry(exe: &str) -> Value {
    json!({"type": "local", "command": [exe, "mcp"], "enabled": true, "timeout": DAY * 1000})
}

#[test]
fn opencode_gets_the_server_and_the_rule_and_is_told_its_shell_stays_on() {
    let home = profile("opencode");
    mark(&home, &["opencode"]);
    let before = tree(&home);
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(json_at(&opencode(&home).join("opencode.json"))["mcp"]["lajush"], opencode_entry(EXE));
    assert!(has_rule(&opencode(&home).join("AGENTS.md")));
    let said = text(&out.stdout);
    assert!(said.contains("no hook") && said.contains("plugin"), "the user is told the shell is not blocked: {said}");
    let installed = tree(&home);
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert_eq!(tree(&home), installed, "a second install changes nothing");
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(tree(&home), before, "uninstall takes away the files install made");
}

#[test]
fn opencode_uses_its_jsonc_file_beside_v2_servers_and_gives_it_back() {
    let home = profile("opencodejsonc");
    mark(&home, &["opencode"]);
    let file = opencode(&home).join("opencode.jsonc");
    let mine = "{\n  // mine\n  \"mcp\": {\"servers\": {\"o\": {\"type\": \"local\", \"command\": [\"x\"]}}},\n}\n";
    std::fs::write(&file, mine).unwrap();
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert!(!opencode(&home).join("opencode.json").exists(), "the file there is the one used");
    let got = std::fs::read_to_string(&file).unwrap();
    assert!(got.contains("// mine") && got.contains("\"lajush\"") && got.contains("\"servers\""), "{got}");
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
    assert!(!backup(&file).exists());
}

#[test]
fn opencode_keeps_reading_claude_md_when_it_has_no_agents_md() {
    let home = profile("opencodeclaudemd");
    mark(&home, &["opencode"]);
    // Without a global AGENTS.md, OpenCode reads this; making one would stop that.
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(home.join(".claude").join("CLAUDE.md"), "# Mine\n").unwrap();
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("rule left out") && said.contains("CLAUDE.md"), "{said}");
    assert!(said.contains("no hook"), "said even with the rule left out: {said}");
    assert!(!opencode(&home).join("AGENTS.md").exists());

    // With an AGENTS.md of the user's, the rule goes in it.
    std::fs::write(opencode(&home).join("AGENTS.md"), "# Also mine\n").unwrap();
    assert_eq!(run(&home, &["install"]).status.code(), Some(0));
    assert!(has_rule(&opencode(&home).join("AGENTS.md")));
    assert_eq!(run(&home, &["uninstall"]).status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(opencode(&home).join("AGENTS.md")).unwrap(), "# Also mine\n");
}

#[test]
fn opencode_is_left_alone_with_both_config_files_or_a_moved_config_folder() {
    let home = profile("opencodeboth");
    mark(&home, &["opencode"]);
    // The documentation does not say which of the two OpenCode reads.
    for name in ["opencode.json", "opencode.jsonc"] {
        std::fs::write(opencode(&home).join(name), "{}").unwrap();
    }
    let before = tree(&home);
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("skipped") && said.contains("opencode.jsonc"), "{said}");
    assert_eq!(tree(&home), before);

    let home = profile("opencodexdg");
    mark(&home, &["opencode"]);
    let before = tree(&home);
    let out = command(Path::new(EXE), &home, &["install"]).env("XDG_CONFIG_HOME", home.join("xdg")).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    assert!(said.contains("skipped") && said.contains("XDG_CONFIG_HOME"), "{said}");
    assert_eq!(tree(&home), before);
}

#[test]
fn omp_and_pi_are_told_their_shell_stays_on() {
    let home = profile("nohookpi");
    mark(&home, &["omp", "pi"]);
    let out = run(&home, &["install"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    // Both pages describe their hooks as TypeScript extension modules.
    let missing: Vec<&str> = ["omp", "pi"]
        .into_iter()
        .filter(|id| !said.lines().any(|l| l.starts_with(&format!("{id}:")) && l.contains("no hook") && l.contains("extension")))
        .collect();
    assert!(missing.is_empty(), "not told: {missing:?}\n{said}");
}

/// Output to a reader that is gone: install and uninstall end as usual, with
/// no panic (exit 101) on the broken pipe.
#[test]
fn a_closed_output_pipe_is_no_panic() {
    let home = profile("closed_pipe");
    mark(&home, &["claude-code", "cursor"]);
    for action in ["install", "uninstall"] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out =
            command(Path::new(EXE), &home, &[action, "--dry-run"]).stdout(writer).stderr(std::process::Stdio::piped()).output().unwrap();
        assert_ne!(out.status.code(), Some(101), "{action}: {}", text(&out.stderr));
        assert!(!text(&out.stderr).contains("panicked"), "{action}: {}", text(&out.stderr));
    }
}
