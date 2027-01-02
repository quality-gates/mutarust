use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_SMOKE_ROOT: AtomicU64 = AtomicU64::new(0);
static INSTALLED_COMMAND: OnceLock<PathBuf> = OnceLock::new();
static INSTALL_CLEANUP_REGISTERED: OnceLock<()> = OnceLock::new();
static PACKAGE_CLEANUP_REGISTERED: OnceLock<()> = OnceLock::new();
static PACKAGE_TARGET: OnceLock<Mutex<Option<SmokeRoot>>> = OnceLock::new();

struct SmokeRoot(PathBuf);

impl Deref for SmokeRoot {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for SmokeRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wait_for_file(path: &Path, message: &str) {
    for _ in 0..1_000 {
        if path.is_file() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{message}");
}

fn wait_for_file_lines(path: &Path, count: usize, message: &str) {
    for _ in 0..1_000 {
        let lines = fs::read_to_string(path)
            .map(|content| content.lines().count())
            .unwrap_or(0);
        if lines >= count {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{message}");
}

#[test]
fn installed_command_prints_help() {
    let root = smoke_root();
    let install = install_command(&root);

    let output = Command::new(command_path(&install))
        .arg("--help")
        .output()
        .expect("installed mutarust must start");

    assert!(output.status.success(), "--help must succeed");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("Mutation testing for Rust"),
        "help must identify the command purpose"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(
            "--git-diff-base REF  Set Git base; default origin/HEAD, then the current branch"
        ),
        "help must document the Git default and fallback"
    );

    let version = Command::new(command_path(&install))
        .arg("--version")
        .output()
        .expect("installed mutarust version command must start");

    assert!(version.status.success(), "--version must succeed");
    assert_eq!(
        String::from_utf8(version.stdout)
            .expect("version output must be UTF-8")
            .trim(),
        format!("mutarust {}", env!("CARGO_PKG_VERSION")),
        "version output must identify the package"
    );
}

#[test]
fn installed_command_lists_builtin_mutators() {
    let root = smoke_root();
    let install = install_command(&root);

    let output = Command::new(command_path(&install))
        .arg("--list-mutators")
        .output()
        .expect("installed mutarust must start");

    assert!(output.status.success(), "--list-mutators must succeed");
    assert_eq!(
        String::from_utf8(output.stdout)
            .expect("mutator list must be UTF-8")
            .trim(),
        "arithmetic/assign_invert\narithmetic/assignment\narithmetic/base\narithmetic/bitwise\narithmetic/negate\nbranch/case\nbranch/else\nbranch/if\ncomposite/field-clear\nconcurrency/goroutine-remove\nconditional/bool-literal\nconditional/negated\nconditional/not\nexpression/comparison\nexpression/context-nil\nexpression/error-guard\nexpression/errorf-wrap\nexpression/logical\nexpression/recover-clear\nexpression/remove\nexpression/string-literal\nloop/break\nloop/condition\nloop/range_break\nnumbers/decrementer\nnumbers/float-negate\nnumbers/incrementer\nselect/case-remove\nselect/default-remove\nstatement/defer-remove\nstatement/remove\nstatement/remove-self-assign\nstatement/return",
        "the built-in mutator list must be stable and sorted"
    );
}

#[test]
fn installed_command_prints_help_with_no_arguments() {
    let root = smoke_root();
    let install = install_command(&root);

    let output = Command::new(command_path(&install))
        .output()
        .expect("installed mutarust must start");

    assert!(output.status.success(), "no-argument help must succeed");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Mutation testing for Rust"),
        "no-argument help must identify the command purpose"
    );
    assert!(
        stdout.contains("--print-ast"),
        "help must document syntax-tree mode"
    );
}

#[test]
fn installed_command_prints_parsed_syntax_trees() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = root.join("print-ast");
    fs::create_dir_all(fixture.join("src")).expect("print-ast fixture must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        "[package]\nname = \"print_ast\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("print-ast manifest must be written");
    let source = fixture.join("src").join("lib.rs");
    fs::write(&source, "pub fn ready() -> bool { true }\n")
        .expect("print-ast source must be written");
    let source_before = fs::read(&source).expect("print-ast source must be readable");

    let output = Command::new(command_path(&install))
        .arg("--print-ast")
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for --print-ast");

    assert!(
        output.status.success(),
        "--print-ast must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("print-ast output must be UTF-8");
    let absolute = source
        .canonicalize()
        .unwrap_or(source.clone())
        .display()
        .to_string();
    assert!(
        stdout.starts_with(&format!("{absolute}\n")),
        "print-ast must identify the source path first"
    );
    assert!(
        stdout.contains("Item::Fn") && stdout.contains("sym: ready"),
        "print-ast must show the parsed Rust syntax"
    );
    assert!(
        stdout.ends_with("\n\n") || stdout.contains("\n\n"),
        "print-ast must separate each source with a blank line"
    );
    assert_eq!(
        fs::read(&source).expect("print-ast source must remain readable"),
        source_before,
        "print-ast must not change the user working tree"
    );
    assert!(
        output.stderr.is_empty(),
        "print-ast must not run tests or print command errors"
    );
}

#[test]
fn installed_command_prints_bash_completion_for_documented_options() {
    let root = smoke_root();
    let install = install_command(&root);
    let command = command_path(&install);

    let all = Command::new(&command)
        .env("GO_FLAGS_COMPLETION", "1")
        .output()
        .expect("completion with no arguments must start");
    assert_eq!(
        all.status.code(),
        Some(2),
        "bash completion must use the mutago completion exit value"
    );
    let all_stdout = String::from_utf8(all.stdout).expect("completion output must be UTF-8");
    let help = Command::new(&command)
        .arg("--help")
        .output()
        .expect("help for completion parity must start");
    assert!(
        help.status.success(),
        "help must succeed for completion parity"
    );
    let help_stdout = String::from_utf8(help.stdout).expect("help output must be UTF-8");
    for option in all_stdout.lines().filter(|line| line.starts_with('-')) {
        assert!(
            help_stdout.contains(option),
            "completion option {option} must appear in documented help"
        );
    }
    assert!(
        all_stdout.lines().any(|line| line == "[TARGET]..."),
        "completion must advertise target arguments"
    );
    for option in [
        "--help",
        "--list-files",
        "--print-ast",
        "--list-mutators",
        "--config",
        "--dry-run",
        "--git-diff-base",
    ] {
        assert!(
            all_stdout.lines().any(|line| line == option),
            "completion must include documented option {option}: {all_stdout}"
        );
    }

    let prefix = Command::new(&command)
        .env("GO_FLAGS_COMPLETION", "1")
        .arg("--li")
        .output()
        .expect("prefixed completion must start");
    assert_eq!(prefix.status.code(), Some(2));
    let prefix_stdout =
        String::from_utf8(prefix.stdout).expect("prefixed completion output must be UTF-8");
    assert_eq!(
        prefix_stdout.lines().collect::<Vec<_>>(),
        vec!["--list-files", "--list-mutators"],
        "prefix completion must match documented list options only"
    );
}

#[test]
fn installed_command_information_modes_match_on_terminal_and_pipe() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = root.join("info-modes");
    fs::create_dir_all(fixture.join("src")).expect("info-mode fixture must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        "[package]\nname = \"info_modes\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("info-mode manifest must be written");
    let source = fixture.join("src").join("lib.rs");
    fs::write(&source, "pub fn ready() -> bool { true }\n")
        .expect("info-mode source must be written");
    let source_before = fs::read(&source).expect("info-mode source must be readable");
    let command = command_path(&install);

    struct InformationMode<'a> {
        args: &'a [&'a str],
        env: Option<(&'a str, &'a str)>,
    }

    let modes = [
        InformationMode {
            args: &[],
            env: None,
        },
        InformationMode {
            args: &["--help"],
            env: None,
        },
        InformationMode {
            args: &["--list-mutators"],
            env: None,
        },
        InformationMode {
            args: &["--list-files", "src/lib.rs"],
            env: None,
        },
        InformationMode {
            args: &["--print-ast", "src/lib.rs"],
            env: None,
        },
        InformationMode {
            args: &[],
            env: Some(("GO_FLAGS_COMPLETION", "1")),
        },
    ];

    for mode in &modes {
        let piped = run_information_mode(&command, &fixture, mode.args, mode.env, false);
        let terminal = run_information_mode(&command, &fixture, mode.args, mode.env, true);
        assert_eq!(
            piped.status_code, terminal.status_code,
            "mode {:?} env {:?} must keep the same exit value on a pipe and a terminal",
            mode.args, mode.env
        );
        if mode.env.is_some() {
            assert_eq!(piped.status_code, Some(2), "completion must exit 2");
        } else {
            assert_eq!(
                piped.status_code,
                Some(0),
                "information mode {:?} must succeed",
                mode.args
            );
        }
        assert_eq!(
            normalize_info_output(&piped.stdout),
            normalize_info_output(&terminal.stdout),
            "mode {:?} must print the same text on a pipe and a terminal",
            mode.args
        );
        assert!(
            !normalize_info_output(&piped.stdout).is_empty(),
            "mode {:?} must print information output",
            mode.args
        );
    }

    assert_eq!(
        fs::read(&source).expect("info-mode source must remain readable"),
        source_before,
        "information modes must not change the user working tree"
    );
}

struct InformationModeOutput {
    status_code: Option<i32>,
    stdout: String,
}

fn run_information_mode(
    command: &Path,
    cwd: &Path,
    args: &[&str],
    env: Option<(&str, &str)>,
    terminal: bool,
) -> InformationModeOutput {
    let output = if terminal {
        run_on_terminal(command, cwd, args, env)
    } else {
        let mut process = Command::new(command);
        process.args(args).current_dir(cwd);
        apply_information_mode_env(&mut process, env);
        process.output().expect("information mode must start")
    };
    InformationModeOutput {
        status_code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    }
}

fn run_on_terminal(
    command: &Path,
    cwd: &Path,
    args: &[&str],
    env: Option<(&str, &str)>,
) -> std::process::Output {
    let mut process = if cfg!(target_os = "linux") {
        let mut command_line = shell_quote(&command.display().to_string());
        for arg in args {
            command_line.push(' ');
            command_line.push_str(&shell_quote(arg));
        }
        let mut process = Command::new("script");
        // `-e` returns the child exit value. Without it, Linux `script` exits 0.
        process.args(["-q", "-e", "-c", &command_line, "/dev/null"]);
        process
    } else {
        let mut process = Command::new("script");
        process.arg("-q").arg("/dev/null").arg(command).args(args);
        process
    };
    process.current_dir(cwd);
    apply_information_mode_env(&mut process, env);
    process
        .output()
        .expect("terminal information mode must start")
}

fn apply_information_mode_env(process: &mut Command, env: Option<(&str, &str)>) {
    // Isolate completion from the host so a pipe and a terminal start equal.
    process.env_remove("GO_FLAGS_COMPLETION");
    if let Some((key, value)) = env {
        process.env(key, value);
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn normalize_info_output(text: &str) -> String {
    let mut output = String::new();
    for character in text.replace("\r\n", "\n").replace('\r', "\n").chars() {
        match character {
            '\u{08}' => {
                output.pop();
            }
            '\u{04}' => {}
            other => output.push(other),
        }
    }
    output
}

#[test]
fn installed_command_classifies_control_flow_fixture_mutants() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_control_flow_fixture(&root);
    let source = fixture.join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("control-flow source must be readable");

    let output = Command::new(command_path(&install))
        .args([
            "--enable",
            "branch/*",
            "--enable",
            "loop/*",
            "--enable",
            "statement/remove",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for the control-flow fixture");

    assert!(
        output.status.success(),
        "control-flow fixture run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("control-flow output must be UTF-8");
    assert!(
        stdout.contains("Killed: 14")
            && stdout.contains("Escaped: 0")
            && stdout.contains("Errored: 0")
            && stdout.contains("Total: 14")
            && stdout.contains("branch/if | 3 | 0 | 0 | 3")
            && stdout.contains("loop/break | 2 | 0 | 0 | 2")
            && stdout.contains("statement/remove | 4 | 0 | 0 | 4"),
        "the fixture must classify every control-flow mutant: {stdout}"
    );
    assert_control_flow_oracle(&fixture, &source_before, &stdout);
    assert_eq!(
        fs::read(&source).expect("control-flow source must remain readable"),
        source_before
    );
    assert!(
        !fixture.join("target").exists(),
        "the control-flow fixture must not get a Cargo target directory"
    );
}

fn assert_control_flow_oracle(fixture: &Path, source: &[u8], stdout: &str) {
    let expected = fs::read_to_string(fixture.join("expected-mutants.txt"))
        .expect("expected control-flow mutants must be readable");
    let results = mutation_results(stdout);
    let source = String::from_utf8(source.to_vec()).expect("control-flow source must be UTF-8");
    let registry = mutarust::Registry::builtins();
    let names = [
        "branch/case",
        "branch/else",
        "branch/if",
        "loop/break",
        "loop/condition",
        "loop/range_break",
        "statement/remove",
    ];
    let mut actual = Vec::new();
    let mut changed_sources = BTreeSet::new();
    let mut duplicate_count = 0;
    let mut state_index = 0;
    for name in names {
        for mutation in registry.get(name).unwrap().mutations(&source) {
            let changed_source = mutation
                .apply(&source)
                .expect("control-flow mutation range must be valid");
            if !changed_sources.insert(changed_source) {
                duplicate_count += 1;
                continue;
            }
            let (range, replacement) = mutation.identity();
            let original = source.get(range).expect("mutation range must be valid");
            let (state, result_name) = results
                .get(state_index)
                .expect("each mutant must have a state");
            assert_eq!(*result_name, name, "result order must match plan order");
            let original = original.replace('\n', "\\n");
            let replacement = replacement.replace('\n', "\\n");
            actual.push(format!("{name} :: {original} :: {replacement} :: {state}"));
            state_index += 1;
        }
    }
    assert_eq!(
        duplicate_count, 1,
        "the installed command fixture must contain one cross-mutator duplicate"
    );
    assert_eq!(state_index, results.len());
    assert_eq!(actual.join("\n") + "\n", expected);
}

fn mutation_results(stdout: &str) -> Vec<(&'static str, &str)> {
    stdout
        .lines()
        .filter_map(|line| {
            [
                ("killed", "Killed"),
                ("escaped", "Escaped"),
                ("errored", "Errored"),
                ("not covered", "NotCovered"),
                ("skipped", "Skipped"),
            ]
            .into_iter()
            .find_map(|(prefix, state)| {
                line.strip_prefix(prefix).and_then(|rest| {
                    rest.split_whitespace()
                        .last()
                        .map(|mutator| (state, mutator))
                })
            })
        })
        .collect()
}

#[test]
fn installed_command_classifies_expression_fixture_mutants() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_expression_fixture(&root);
    let source = fixture.join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("expression fixture source must be readable");

    let output = Command::new(command_path(&install))
        .args([
            "--enable",
            "arithmetic/*",
            "--enable",
            "conditional/*",
            "--enable",
            "expression/*",
            "--enable",
            "numbers/*",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for the expression fixture");

    assert!(
        output.status.success(),
        "expression fixture run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("expression output must be UTF-8");
    assert!(
        stdout.contains("Killed: 22")
            && stdout.contains("Escaped: 1")
            && stdout.contains("Errored: 0")
            && stdout.contains("Total: 23")
            && stdout.contains("conditional/negated | 2 | 0 | 0 | 2")
            && stdout.contains("expression/comparison | 0 | 1 | 0 | 1")
            && stdout.contains("expression/remove | 4 | 0 | 0 | 4")
            && stdout.contains("expression/error-guard | 1 | 0 | 0 | 1")
            && stdout.contains("numbers/decrementer | 2 | 0 | 0 | 2")
            && stdout.contains("numbers/incrementer | 2 | 0 | 0 | 2"),
        "the fixture must classify every valid expression mutant: {stdout}"
    );
    let expected = fs::read_to_string(fixture.join("expected-mutants.txt"))
        .expect("expected expression mutants must be readable");
    let states = stdout
        .lines()
        .filter_map(|line| {
            ["killed", "escaped", "errored", "not covered", "skipped"]
                .into_iter()
                .find_map(|state| {
                    line.strip_prefix(state).and_then(|rest| {
                        rest.split_whitespace()
                            .last()
                            .map(|mutator| (state, mutator))
                    })
                })
        })
        .collect::<Vec<_>>();
    let source_text =
        String::from_utf8(source_before.clone()).expect("expression fixture source must be UTF-8");
    let registry = mutarust::Registry::builtins();
    let mut state_index = 0;
    let mut actual = Vec::new();
    for name in registry.names().filter(|name| {
        !name.starts_with("branch/") && !name.starts_with("loop/") && *name != "statement/remove"
    }) {
        for mutation in registry
            .get(name)
            .expect("the built-in mutator must exist")
            .mutations(&source_text)
        {
            let (range, replacement) = mutation.identity();
            let original = source_text
                .get(range)
                .expect("a fixture mutation range must be valid");
            let (state, result_name) = states
                .get(state_index)
                .expect("each generated mutation must have a result");
            assert_eq!(*result_name, name, "result order must match plan order");
            let state = match *state {
                "killed" => "Killed",
                "escaped" => "Escaped",
                "errored" => "Errored",
                "not covered" => "NotCovered",
                "skipped" => "Skipped",
                _ => unreachable!("the state filter accepts known states only"),
            };
            actual.push(format!("{name} :: {original} :: {replacement} :: {state}"));
            state_index += 1;
        }
    }
    assert_eq!(state_index, states.len());
    assert_eq!(actual.join("\n") + "\n", expected);
    assert_eq!(
        fs::read(&source).expect("expression fixture source must remain readable"),
        source_before
    );
    assert!(
        !fixture.join("target").exists(),
        "the expression fixture must not get a Cargo target directory"
    );
}

#[test]
fn installed_command_classifies_value_fixture_mutants() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_value_fixture(&root);
    let source = fixture.join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("value fixture source must be readable");

    let output = Command::new(command_path(&install))
        .args([
            "--enable",
            "composite/field-clear",
            "--enable",
            "expression/context-nil",
            "--enable",
            "statement/remove-self-assign",
            "--enable",
            "statement/return",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for the value fixture");

    assert!(
        output.status.success(),
        "value fixture run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("value output must be UTF-8");
    assert!(
        stdout.contains("Killed: 9")
            && stdout.contains("Escaped: 1")
            && stdout.contains("Errored: 0")
            && stdout.contains("Skipped: 1")
            && stdout.contains("Total: 11")
            && stdout.contains("composite/field-clear | 4 | 0 | 0 | 4")
            && stdout.contains("expression/context-nil | 1 | 0 | 1 | 2")
            && stdout.contains("statement/remove-self-assign | 0 | 1 | 0 | 1")
            && stdout.contains("statement/return | 4 | 0 | 0 | 4"),
        "the fixture must classify every value mutant: {stdout}"
    );
    assert_value_oracle(&fixture, &source_before, &stdout);
    assert_eq!(
        fs::read(&source).expect("value source must remain readable"),
        source_before
    );
    assert!(
        !fixture.join("target").exists(),
        "the value fixture must not get a Cargo target directory"
    );
}

#[test]
fn installed_command_classifies_concurrency_and_selection_fixture_mutants() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_concurrency_selection_fixture(&root);
    let source = fixture.join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("concurrency source must be readable");

    let output = Command::new(command_path(&install))
        .args([
            "--workers",
            "1",
            "--enable",
            "concurrency/*",
            "--enable",
            "select/*",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for the concurrency fixture");

    assert!(
        output.status.success(),
        "concurrency fixture run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("concurrency output must be UTF-8");
    assert!(
        stdout.contains("Killed: 13")
            && stdout.contains("Escaped: 2")
            && stdout.contains("Errored: 0")
            && stdout.contains("Skipped: 0")
            && stdout.contains("Total: 15")
            && stdout.contains("concurrency/goroutine-remove | 8 | 1 | 0 | 9")
            && stdout.contains("select/case-remove | 3 | 1 | 0 | 4")
            && stdout.contains("select/default-remove | 2 | 0 | 0 | 2"),
        "the fixture must classify each concurrency and selection mutant: {stdout}"
    );
    assert_eq!(
        stable_mutant_ids(&stdout),
        vec![
            "da7a72038a6e705f827b374dcfa1f021",
            "dfb5cb6454dbd48ba9e3be2ef434f7f1",
            "9ab9229d93c295e47b2af77c55c8b947",
            "24f6ecba07d1a73e84581275625af761",
            "7e46fea7c893afcf1266055160731272",
            "008c257b53da2c9e02eb85fe124aa440",
            "b271fa942ec99f38515ffb2cb31737f9",
            "7d5c591835ce42b8f19aefa5b517c69e",
            "dfbc1564e0bfd5bc7436fea6a9c7c520",
            "025ae38052f5cdfc073e9d11368f082d",
            "a5002ed7f2f8e877fa36a1bec33278a6",
            "0370f0994b87087371d98c5fa2653b27",
            "cc042cd55cd347f0e8d078c984329142",
            "fdc0bda58143f2580479b12df42e7e77",
            "25ee32fe7b8ee9f7e088093a311d6692",
        ],
        "the concurrency fixture IDs must stay stable: {stdout}"
    );
    assert!(
        stdout.contains("--- src/lib.rs")
            && stdout.contains("-    thread::spawn(move || {")
            && stdout.contains("+    (move || {")
            && stdout
                .contains("-        value = async { \"outer-first\" }, if mode == 1 => value,"),
        "the concurrency fixture must show readable diffs: {stdout}"
    );
    assert_concurrency_selection_oracle(&fixture, &source_before, &stdout);

    let custom = Command::new(command_path(&install))
        .args(["--enable", "select/*", "--exec", "true"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with a custom command");
    assert!(custom.status.success(), "selection custom run must succeed");
    let custom_stdout =
        String::from_utf8(custom.stdout).expect("selection custom output must be UTF-8");
    assert!(
        custom_stdout.contains("Skipped: 6") && custom_stdout.contains("Total: 6"),
        "selection candidates without Cargo proof must be skipped: {custom_stdout}"
    );
    assert_eq!(
        fs::read(&source).expect("concurrency source must remain readable"),
        source_before
    );
    assert!(
        !fixture.join("target").exists(),
        "the concurrency fixture must not get a Cargo target directory"
    );
}

fn assert_concurrency_selection_oracle(fixture: &Path, source: &[u8], stdout: &str) {
    let expected = fs::read_to_string(fixture.join("expected-mutants.txt"))
        .expect("expected concurrency mutants must be readable");
    let results = mutation_results(stdout);
    let source = String::from_utf8(source.to_vec()).expect("concurrency source must be UTF-8");
    let registry = mutarust::Registry::builtins();
    let names = [
        "concurrency/goroutine-remove",
        "select/case-remove",
        "select/default-remove",
    ];
    let mut actual = Vec::new();
    let mut state_index = 0;
    for name in names {
        for mutation in registry.get(name).unwrap().mutations(&source) {
            let (range, replacement) = mutation.identity();
            let original = source.get(range).expect("mutation range must be valid");
            let (state, result_name) = results
                .get(state_index)
                .expect("each concurrency mutant must have a state");
            assert_eq!(*result_name, name, "result order must match plan order");
            actual.push(format!(
                "{name} :: {} :: {} :: {state}",
                original.replace('\n', "\\n"),
                replacement.replace('\n', "\\n")
            ));
            state_index += 1;
        }
    }
    assert_eq!(state_index, results.len());
    assert_eq!(actual.join("\n") + "\n", expected);
}

#[test]
fn installed_command_classifies_error_panic_and_cleanup_fixture_mutants() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_error_panic_cleanup_fixture(&root);
    let source = fixture.join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("error fixture source must be readable");

    let output = Command::new(command_path(&install))
        .args([
            "--workers",
            "1",
            "--enable",
            "expression/errorf-wrap",
            "--enable",
            "expression/recover-clear",
            "--enable",
            "statement/defer-remove",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for the error fixture");

    assert!(
        output.status.success(),
        "error fixture run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("error output must be UTF-8");
    assert!(
        stdout.contains("Killed: 3")
            && stdout.contains("Escaped: 3")
            && stdout.contains("Errored: 0")
            && stdout.contains("Skipped: 1")
            && stdout.contains("Total: 7")
            && stdout.contains("expression/errorf-wrap | 1 | 1 | 0 | 2")
            && stdout.contains("expression/recover-clear | 1 | 1 | 0 | 2")
            && stdout.contains("statement/defer-remove | 1 | 1 | 1 | 3"),
        "the fixture must classify each error, panic, and cleanup mutant: {stdout}"
    );
    assert_eq!(
        stable_mutant_ids(&stdout),
        vec![
            "ba130386994e969a61fba20bd9efea6e",
            "e07eaab28c22849c0ac5787dd7e2436f",
            "2609b2967ac366d27b8373d14d364564",
            "4e8e6f23d4ebd7340d39c685fe7ef120",
            "1632a5d983edb4bea3aa4ab94bba802f",
            "c125416f1e975c22130fd3329ec65797",
            "0628e52a8c0aca297e73279f220b0588",
        ],
        "the error fixture IDs must stay stable: {stdout}"
    );
    assert!(
        stdout.contains("-        ::std::option::Option::Some(&self.cause)")
            && stdout.contains("+        ::core::option::Option::None")
            && stdout.contains("-    ::std::panic::catch_unwind(|| 7).is_ok()")
            && stdout.contains("+    match ::std::panic::catch_unwind(|| 7)")
            && stdout.contains("-    ::core::mem::drop(cleanup);"),
        "the error fixture must show readable diffs: {stdout}"
    );
    assert_error_panic_cleanup_oracle(&fixture, &source_before, &stdout);
    assert_eq!(
        fs::read(&source).expect("error fixture source must remain readable"),
        source_before
    );
    assert!(
        !fixture.join("target").exists(),
        "the error fixture must not get a Cargo target directory"
    );
}

fn assert_error_panic_cleanup_oracle(fixture: &Path, source: &[u8], stdout: &str) {
    let expected = fs::read_to_string(fixture.join("expected-mutants.txt"))
        .expect("expected error mutants must be readable");
    let results = mutation_results(stdout);
    let source = String::from_utf8(source.to_vec()).expect("error source must be UTF-8");
    let registry = mutarust::Registry::builtins();
    let names = [
        "expression/errorf-wrap",
        "expression/recover-clear",
        "statement/defer-remove",
    ];
    let mut actual = Vec::new();
    let mut state_index = 0;
    for name in names {
        for mutation in registry.get(name).unwrap().mutations(&source) {
            let (range, replacement) = mutation.identity();
            let original = source
                .get(range)
                .expect("error mutation range must be valid");
            let (state, result_name) = results
                .get(state_index)
                .expect("each error mutant must have a state");
            assert_eq!(*result_name, name, "result order must match plan order");
            actual.push(format!(
                "{name} :: {} :: {} :: {state}",
                original.replace('\n', "\\n"),
                replacement.replace('\n', "\\n")
            ));
            state_index += 1;
        }
    }
    assert_eq!(state_index, results.len());
    assert_eq!(actual.join("\n") + "\n", expected);
}

#[cfg(unix)]
#[test]
fn custom_command_skips_a_value_mutant_that_does_not_compile() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_value_fixture(&root);
    let source = fixture.join("src").join("lib.rs");
    let manifest = fixture.join("Cargo.toml");
    let manifest_text = fs::read_to_string(&manifest).expect("value manifest must be readable");
    fs::write(
        &manifest,
        format!("{manifest_text}\n[features]\nrequired = []\n"),
    )
    .expect("value manifest must require an explicit feature");
    let source_text = fs::read_to_string(&source).expect("value source must be readable");
    fs::write(
        &source,
        format!(
            "#[cfg(not(feature = \"required\"))]\ncompile_error!(\"required feature is missing\");\n{source_text}\nstruct String;\npub fn custom_string(value: String) -> String {{ return value; }}\n#[allow(non_camel_case_types)] trait unwrap_context {{}}\nfn shadowed(_: Option<i32>) {{}}\npub fn shadowing_value() {{ let shadowed = core::convert::identity; shadowed(Some(1)); }}\npub fn shadowing_if(generic: fn(Option<i32>)) {{ if let Some(shadowed) = Some(generic) {{ shadowed(Some(1)); }} }}\npub fn shadowing_while() {{ while let Some(shadowed) = None::<fn(Option<i32>)> {{ shadowed(Some(1)); }} }}\npub fn shadowing_for(values: [fn(Option<i32>); 0]) {{ for shadowed in values {{ shadowed(Some(1)); }} }}\nmod other {{ pub fn imported<T>(_: Option<T>) {{}} }}\nfn imported(_: Option<i32>) {{}}\npub fn shadowing_import() {{ use other::imported; imported(Some(1)); }}\nfn generic_consume<T>(value: Option<i32>, _: T) -> i32 {{ value.unwrap_or(-1) }}\npub fn generic_parameter() -> i32 {{ generic_consume(Some(1), ()) }}\npub fn before_binding() -> i32 {{ let result = unwrap_context(Some(1)); let unwrap_context: fn(i32) -> i32 = core::convert::identity; let _ = unwrap_context; result }}\n#[cfg(test)] mod scope_tests {{ #[test] fn checks_proved_calls() {{ assert_eq!(super::generic_parameter(), 1); assert_eq!(super::before_binding(), 1); }} }}\n"
        ),
    )
    .expect("value source must require the feature");
    let command = root.join("feature-command");
    fs::write(
        &command,
        "#!/bin/sh\nif ! \"$MUTARUST_REAL_CARGO\" test --features required --no-run --quiet; then\n  exit 2\nfi\nif \"$MUTARUST_REAL_CARGO\" test --features required --quiet; then\n  exit 1\nfi\nexit 0\n",
    )
    .expect("feature command must be written");
    fs::set_permissions(&command, fs::Permissions::from_mode(0o755))
        .expect("feature command must be executable");

    let output = Command::new(command_path(&install))
        .args([
            "--enable",
            "expression/context-nil",
            "--enable",
            "statement/return",
            "--exec",
        ])
        .arg(&command)
        .arg(&source)
        .current_dir(&fixture)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .output()
        .expect("installed mutarust must start the custom command");

    assert!(
        output.status.success(),
        "custom mutation run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("custom output must be UTF-8");
    assert!(
        stdout.contains("Killed: 5")
            && stdout.contains("Skipped: 9")
            && stdout.contains("Total: 14")
            && stdout.contains("expression/context-nil | 3 | 0 | 6 | 9")
            && stdout.contains("statement/return | 2 | 0 | 3 | 5"),
        "the invalid custom-command mutant must be skipped: {stdout}"
    );
}

fn assert_value_oracle(fixture: &Path, source: &[u8], stdout: &str) {
    let expected = fs::read_to_string(fixture.join("expected-mutants.txt"))
        .expect("expected value mutants must be readable");
    let results = mutation_results(stdout);
    let source = String::from_utf8(source.to_vec()).expect("value source must be UTF-8");
    let registry = mutarust::Registry::builtins();
    let names = [
        "composite/field-clear",
        "expression/context-nil",
        "statement/remove-self-assign",
        "statement/return",
    ];
    let mut actual = Vec::new();
    let mut state_index = 0;
    for name in names {
        for mutation in registry.get(name).unwrap().mutations(&source) {
            let (range, replacement) = mutation.identity();
            let original = source.get(range).expect("mutation range must be valid");
            let (state, result_name) = results
                .get(state_index)
                .expect("each value mutant must have a state");
            assert_eq!(*result_name, name, "result order must match plan order");
            let original = original.replace('\n', "\\n");
            let replacement = replacement.replace('\n', "\\n");
            actual.push(format!("{name} :: {original} :: {replacement} :: {state}"));
            state_index += 1;
        }
    }
    assert_eq!(state_index, results.len());
    assert_eq!(actual.join("\n") + "\n", expected);
}

#[test]
fn installed_command_reads_yaml_configuration_and_command_options_take_priority() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let configuration = fixture.join("mutarust.yml");
    fs::write(
        &configuration,
        "skip_without_test: false\nskip_with_cfg: false\njson_output: false\nhtml_output: false\nsilent_mode: true\nmin_msi: 51\nmin_covered_msi: 0\nexclude_dirs: []\ndisable_mutators: []\nenable_mutators:\n  - conditional/bool-literal\nignore_source_lines:\n  - '^// generated'\n",
    )
    .expect("Mutarust configuration must be written");

    let silent = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&configuration)
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with configuration");

    assert_eq!(
        silent.status.code(),
        Some(4),
        "a configured total-score gate must return exit value 4: {}",
        String::from_utf8_lossy(&silent.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&silent.stdout).contains("escaped "),
        "silent configuration must hide mutant status output"
    );

    let command_setting = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&configuration)
        .args(["--no-silent", "--min-msi", "50"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with a command setting");

    assert!(
        command_setting.status.success(),
        "the command setting must succeed: {}",
        String::from_utf8_lossy(&command_setting.stderr)
    );
    assert!(
        String::from_utf8_lossy(&command_setting.stdout).contains("escaped "),
        "a command setting must take priority over the configuration value"
    );

    let disabled = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&configuration)
        .args(["--disable", "conditional/bool-literal", "--min-msi", "0"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with a mutator command setting");

    assert!(
        disabled.status.success(),
        "the mutator command setting must succeed: {}",
        String::from_utf8_lossy(&disabled.stderr)
    );
    let disabled_output =
        String::from_utf8(disabled.stdout).expect("disabled mutator output must be UTF-8");
    assert!(
        disabled_output.contains("Killed: 0") && disabled_output.contains("Escaped: 0"),
        "a command mutator denylist must change the configuration selection: {disabled_output}"
    );
}

#[test]
fn installed_command_excludes_cfg_test_modules_from_mutation() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    fs::write(
        &source,
        "pub fn checked() -> bool { let value = true; value }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn keeps_checked() {\n        let expected = true;\n        assert_eq!(super::checked(), expected);\n    }\n}\n",
    )
    .expect("cfg(test) fixture source must be written");

    let output = Command::new(command_path(&install))
        .args(["--enable", "conditional/bool-literal", "--dry-run"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for cfg(test) exclusion");

    assert!(
        output.status.success(),
        "cfg(test) exclusion must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("cfg(test) output must be UTF-8");
    assert!(
        stdout.contains("Total: 1 mutation(s) would be generated"),
        "#[cfg(test)] modules must not contribute mutants: {stdout}"
    );
}

#[test]
fn installed_command_applies_skip_without_test_and_skip_with_cfg() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    fs::write(
        &source,
        "pub fn checked() -> bool { let value = true; value }\n\n#[cfg(feature = \"extra\")]\npub fn gated() -> bool { let value = true; value }\n",
    )
    .expect("skip policy source must be written");
    let without_tests = fixture.join("skip-without-test.yml");
    fs::write(
        &without_tests,
        "skip_without_test: true\nenable_mutators:\n  - conditional/bool-literal\n",
    )
    .expect("skip_without_test configuration must be written");
    let without_tests_run = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&without_tests)
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with skip_without_test");
    assert!(
        without_tests_run.status.success(),
        "skip_without_test must succeed: {}",
        String::from_utf8_lossy(&without_tests_run.stderr)
    );
    let without_tests_stdout = String::from_utf8(without_tests_run.stdout)
        .expect("skip_without_test output must be UTF-8");
    assert!(
        without_tests_stdout.contains("Total: 0"),
        "a source without #[cfg(test)] must produce no mutants: {without_tests_stdout}"
    );

    fs::write(
        &source,
        "pub fn checked() -> bool { let value = true; value }\n\n#[cfg(feature = \"extra\")]\npub fn gated() -> bool { let value = true; value }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn keeps_checked() {\n        assert!(super::checked());\n    }\n}\n",
    )
    .expect("skip_with_cfg source must be written");
    let with_cfg = fixture.join("skip-with-cfg.yml");
    fs::write(
        &with_cfg,
        "skip_with_cfg: true\nenable_mutators:\n  - conditional/bool-literal\n",
    )
    .expect("skip_with_cfg configuration must be written");
    let with_cfg_run = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&with_cfg)
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with skip_with_cfg");
    assert!(
        with_cfg_run.status.success(),
        "skip_with_cfg must succeed: {}",
        String::from_utf8_lossy(&with_cfg_run.stderr)
    );
    let with_cfg_stdout =
        String::from_utf8(with_cfg_run.stdout).expect("skip_with_cfg output must be UTF-8");
    assert!(
        with_cfg_stdout.contains("Total: 1") && with_cfg_stdout.contains("Killed: 1"),
        "skip_with_cfg must keep unguarded mutants and drop cfg-gated ones: {with_cfg_stdout}"
    );
}

#[test]
fn installed_command_ignore_msi_with_no_mutations_and_html_output_flag() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    fs::write(&source, "pub fn checked() -> bool { true }\n")
        .expect("no-mutant source must be written");

    let failed_gate = Command::new(command_path(&install))
        .args(["--enable", "conditional/bool-literal", "--min-msi", "75"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with an empty score gate");
    assert_eq!(
        failed_gate.status.code(),
        Some(4),
        "zero mutants with a positive min-msi must fail: {}",
        String::from_utf8_lossy(&failed_gate.stderr)
    );

    let ignored = Command::new(command_path(&install))
        .args([
            "--enable",
            "conditional/bool-literal",
            "--min-msi",
            "75",
            "--ignore-msi-with-no-mutations",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with ignore-msi-with-no-mutations");
    assert!(
        ignored.status.success(),
        "ignore-msi-with-no-mutations must pass with zero mutants: {}",
        String::from_utf8_lossy(&ignored.stderr)
    );

    fs::write(
        &source,
        "pub fn checked() -> bool { let value = true; value }\n",
    )
    .expect("html output source must be written");
    let html = Command::new(command_path(&install))
        .args([
            "--enable",
            "conditional/bool-literal",
            "--html-output",
            "--silent",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with --html-output");
    assert!(
        html.status.success(),
        "--html-output must succeed: {}",
        String::from_utf8_lossy(&html.stderr)
    );
    assert!(
        fixture.join("mutarust-report.html").is_file(),
        "--html-output must write mutarust-report.html"
    );

    let covered_config = fixture.join("covered-msi.yml");
    fs::write(
        &covered_config,
        "min_covered_msi: 80\nenable_mutators:\n  - conditional/bool-literal\n",
    )
    .expect("covered-msi configuration must be written");
    let covered_gate = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&covered_config)
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with configured min_covered_msi");
    assert_eq!(
        covered_gate.status.code(),
        Some(4),
        "configured min_covered_msi without --coverage must return exit value 4: {}",
        String::from_utf8_lossy(&covered_gate.stderr)
    );
    assert!(
        String::from_utf8_lossy(&covered_gate.stderr).contains("covered-code mutation score"),
        "configured min_covered_msi must name the covered-code gate: {}",
        String::from_utf8_lossy(&covered_gate.stderr)
    );
}

#[test]
fn installed_command_filters_mutator_and_source_candidates() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let excluded = fixture
        .join("checked")
        .join("src")
        .join("excluded")
        .join("mod.rs");
    fs::create_dir_all(
        excluded
            .parent()
            .expect("excluded source must have a parent directory"),
    )
    .expect("excluded source directory must be created");
    fs::write(
        &excluded,
        "pub fn excluded() -> bool { let value = true; value }\n",
    )
    .expect("excluded source must be written");
    fs::write(
        &source,
        "pub fn checked() -> bool { let value = true; value }\npub fn ignored_by_line() -> bool { let value = true; value }\n",
    )
    .expect("source filtering fixture must be written");
    let configuration = fixture.join("filter.yml");
    for prefix in [
        "checked/src/excluded",
        "checked/src/excluded/",
        "./checked/src/excluded",
        "./checked/src/excluded/",
    ] {
        fs::write(
            &configuration,
            format!(
                "enable_mutators:\n  - conditional/*\nexclude_dirs:\n  - {prefix}\nignore_source_lines:\n  - ignored_by_line\n"
            ),
        )
        .expect("source filter configuration must be written");

        let filtered = Command::new(command_path(&install))
            .args(["--config"])
            .arg(&configuration)
            .args([&source, &excluded])
            .current_dir(&fixture)
            .output()
            .expect("installed mutarust must start with source filters");
        assert!(
            filtered.status.success(),
            "source filters must succeed for {prefix:?}: {}",
            String::from_utf8_lossy(&filtered.stderr)
        );
        let filtered_output =
            String::from_utf8(filtered.stdout).expect("source filter output must be UTF-8");
        assert!(
            filtered_output.contains("Killed: 1") && filtered_output.contains("Total: 1"),
            "the directory and source-line filters must remove candidates for {prefix:?}: {filtered_output}"
        );
    }

    let external_directory = root.join("excluded-external");
    fs::create_dir_all(&external_directory).expect("external source directory must be created");
    let external_source = external_directory.join("generated.rs");
    fs::write(
        &external_source,
        "pub fn excluded_external() -> bool { true }\n",
    )
    .expect("external source must be written");
    let external_configuration = fixture.join("external-filter.yml");
    fs::write(
        &external_configuration,
        format!("exclude_dirs:\n  - {}\n", external_directory.display()),
    )
    .expect("external source configuration must be written");
    let external_filtered = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&external_configuration)
        .arg(&external_source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must skip an excluded external source");
    assert!(
        external_filtered.status.success(),
        "an excluded external source must not require a Cargo workspace: {}",
        String::from_utf8_lossy(&external_filtered.stderr)
    );
    assert!(
        String::from_utf8_lossy(&external_filtered.stdout).contains("Total: 0"),
        "an excluded external source must have no mutation candidates"
    );

    let matched = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&configuration)
        .args(["--match", "^checked$"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with a function filter");
    assert!(
        matched.status.success(),
        "a valid function filter must succeed: {}",
        String::from_utf8_lossy(&matched.stderr)
    );
    assert!(
        String::from_utf8_lossy(&matched.stdout).contains("Total: 1"),
        "the function filter must select only the matching function"
    );

    let nested = fixture.join("checked").join("src").join("nested.rs");
    fs::write(
        &nested,
        "pub fn outer() -> bool {\n    fn inner() -> bool { let value = true; value }\n    let value = true;\n    value\n}\n",
    )
    .expect("nested function source must be written");
    let nested_match = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&configuration)
        .args(["--match", "^outer$"])
        .arg(&nested)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with a nested function filter");
    assert!(
        nested_match.status.success(),
        "a nested function filter must succeed: {}",
        String::from_utf8_lossy(&nested_match.stderr)
    );
    assert!(
        String::from_utf8_lossy(&nested_match.stdout).contains("Total: 1"),
        "a function filter must not select a nested function with another name"
    );

    let disabled_configuration = fixture.join("disabled-filter.yml");
    fs::write(
        &disabled_configuration,
        "enable_mutators:\n  - conditional/*\ndisable_mutators:\n  - conditional/bool-literal\n",
    )
    .expect("disabled filter configuration must be written");
    let configured_denylist = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&disabled_configuration)
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with a configuration denylist");
    assert!(configured_denylist.status.success());
    assert!(
        String::from_utf8_lossy(&configured_denylist.stdout).contains("Total: 0"),
        "a configuration denylist must remove an allowed mutator"
    );
    let command_denylist = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&configuration)
        .args(["--disable", "conditional/*"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with a command denylist");
    assert!(command_denylist.status.success());
    assert!(
        String::from_utf8_lossy(&command_denylist.stdout).contains("Total: 0"),
        "a command denylist must remove an allowed mutator"
    );

    let annotations = fixture.join("checked").join("src").join("annotations.rs");
    fs::write(
        &annotations,
        "pub fn allowed() -> bool { let value = true; value }\n\n// mutator-disable-func\npub fn function_all() -> bool { let value = true; value }\n\n// mutator-disable-func conditional/bool-literal\n#[inline]\npub fn function_selected() -> bool { let value = true; value }\n\n// mutator-disable-next-line\npub fn next_line_all() -> bool { let value = true; value }\n\n// mutator-disable-next-line conditional/bool-literal\npub fn next_line_selected() -> bool { let value = true; value }\n\n// mutator-disable-regexp regexp_all\npub fn regexp_all() -> bool { let value = true; value }\n\n// mutator-disable-regexp regexp_selected conditional/bool-literal\npub fn regexp_selected() -> bool { let value = true; value }\n",
    )
    .expect("annotation fixture must be written");
    let annotations_elsewhere = fixture
        .join("checked")
        .join("src")
        .join("annotations_elsewhere.rs");
    fs::write(
        &annotations_elsewhere,
        "pub fn regexp_all_elsewhere() -> bool { let value = true; value }\n",
    )
    .expect("second annotation fixture must be written");
    let annotated = Command::new(command_path(&install))
        .args(["--config"])
        .arg(&configuration)
        .arg(&annotations)
        .arg(&annotations_elsewhere)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with annotations");
    assert!(
        annotated.status.success(),
        "valid annotations must succeed: {}",
        String::from_utf8_lossy(&annotated.stderr)
    );
    assert!(
        String::from_utf8_lossy(&annotated.stdout).contains("Total: 2"),
        "the three annotation forms must remove marked candidates only in their file"
    );

    let documented = fixture.join("checked").join("src").join("documented.rs");
    fs::write(
        &documented,
        "/// Adds two values.\n// mutator-disable-func arithmetic/base\npub fn add(left: i32, right: i32) -> i32 { let value = true; let _ = left + right; value }\n",
    )
    .expect("documented function annotation fixture must be written");
    let documented_arithmetic = Command::new(command_path(&install))
        .args(["--enable", "arithmetic/base", "--dry-run"])
        .arg(&documented)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with a documented function annotation");
    assert!(
        documented_arithmetic.status.success(),
        "a function annotation after a doc comment must not stop the run: {}",
        String::from_utf8_lossy(&documented_arithmetic.stderr)
    );
    assert!(
        String::from_utf8_lossy(&documented_arithmetic.stdout)
            .contains("Total: 0 mutation(s) would be generated"),
        "the function annotation must disable arithmetic/base: {}",
        String::from_utf8_lossy(&documented_arithmetic.stdout)
    );
    let documented_bool = Command::new(command_path(&install))
        .args(["--enable", "conditional/bool-literal", "--dry-run"])
        .arg(&documented)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with other mutators on a documented function");
    assert!(
        documented_bool.status.success(),
        "other mutators on a documented function must succeed: {}",
        String::from_utf8_lossy(&documented_bool.stderr)
    );
    assert!(
        String::from_utf8_lossy(&documented_bool.stdout)
            .contains("Total: 1 mutation(s) would be generated"),
        "other mutators must still produce mutants: {}",
        String::from_utf8_lossy(&documented_bool.stdout)
    );
    fs::write(
        &documented,
        "// mutator-disable-func arithmetic/base\n/// Adds two values.\npub fn add(left: i32, right: i32) -> i32 { left + right }\n",
    )
    .expect("annotation above doc comment fixture must be written");
    let above_doc = Command::new(command_path(&install))
        .args(["--enable", "arithmetic/base", "--dry-run"])
        .arg(&documented)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with an annotation above a doc comment");
    assert!(
        above_doc.status.success(),
        "a function annotation above a doc comment must succeed: {}",
        String::from_utf8_lossy(&above_doc.stderr)
    );
    assert!(
        String::from_utf8_lossy(&above_doc.stdout)
            .contains("Total: 0 mutation(s) would be generated"),
        "a function annotation above a doc comment must disable the mutator: {}",
        String::from_utf8_lossy(&above_doc.stdout)
    );

    fs::write(
        &annotations,
        "// mutator-disable-next-line unknown/mutator\npub fn invalid_annotation() -> bool { true }\n",
    )
    .expect("invalid annotation fixture must be written");
    let invalid_annotation = Command::new(command_path(&install))
        .arg(&annotations)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject an invalid annotation");
    assert_eq!(
        invalid_annotation.status.code(),
        Some(3),
        "an invalid annotation must return the source error value"
    );
    assert!(
        String::from_utf8_lossy(&invalid_annotation.stderr).contains("unknown annotation mutator"),
        "an invalid annotation must identify the bad mutator"
    );

    for (contents, expected) in [
        (
            "// mutator-disable-regexp ( *\npub fn invalid_annotation() -> bool { true }\n",
            "invalid annotation regular expression",
        ),
        (
            "// mutator-disable-func\n\npub fn invalid_annotation() -> bool { true }\n",
            "function annotation must be directly before a function",
        ),
    ] {
        fs::write(&annotations, contents).expect("invalid annotation fixture must be written");
        let invalid_annotation = Command::new(command_path(&install))
            .arg(&annotations)
            .current_dir(&fixture)
            .output()
            .expect("installed mutarust must reject an invalid annotation");
        assert_eq!(invalid_annotation.status.code(), Some(3));
        assert!(
            String::from_utf8_lossy(&invalid_annotation.stderr).contains(expected),
            "an invalid annotation must have a clear diagnostic"
        );
    }

    let invalid_match = Command::new(command_path(&install))
        .args(["--match", "("])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject an invalid function filter");
    assert_eq!(
        invalid_match.status.code(),
        Some(3),
        "an invalid function filter must return the source error value"
    );
    assert!(
        String::from_utf8_lossy(&invalid_match.stderr)
            .contains("invalid --match regular expression"),
        "an invalid function filter must have a clear diagnostic"
    );
}

#[test]
fn installed_command_rejects_invalid_configuration() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let missing = fixture.join("missing.yml");
    assert!(
        !missing.exists(),
        "the missing configuration fixture must not exist"
    );
    let missing_error = configuration_error(&install, &fixture, &source, &missing);
    assert!(
        missing_error.contains("could not read configuration")
            && missing_error.contains("missing.yml"),
        "a missing configuration file must identify its path: {missing_error}"
    );

    let cases = [
        ("unknown.yml", "unknown_setting: true\n", "unknown field"),
        (
            "score.yml",
            "min_msi: 101\n",
            "min_msi must be a whole percentage",
        ),
        (
            "wrong-type.yml",
            "silent_mode: enabled\n",
            "could not parse configuration",
        ),
        (
            "empty-directory.yml",
            "exclude_dirs:\n  - ''\n",
            "exclude_dirs[0] must not be empty",
        ),
        (
            "regular-expression.yml",
            "ignore_source_lines:\n  - '('\n",
            "invalid regular expression",
        ),
        (
            "mutator.yml",
            "enable_mutators:\n  - conditional/*/wrong\n",
            "must be a mutator name or a group pattern",
        ),
        (
            "unknown-mutator.yml",
            "disable_mutators:\n  - value/does-not-exist\n",
            "does not match an available mutator",
        ),
    ];
    for (name, contents, expected) in cases {
        let configuration = fixture.join(name);
        fs::write(&configuration, contents).expect("invalid configuration must be written");
        let error = configuration_error(&install, &fixture, &source, &configuration);
        assert!(
            error.contains(expected) && error.contains(name),
            "invalid configuration must have a clear diagnostic: {error}"
        );
    }

    let output = Command::new(command_path(&install))
        .args(["--list-mutators", "--config", "mutarust.yml"])
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with incompatible options");
    assert!(
        !output.status.success(),
        "an unsupported option combination must fail"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("does not accept configuration"),
        "an unsupported option combination must have a clear diagnostic"
    );
}

#[test]
fn package_contains_the_configuration_contract() {
    let root = smoke_root();
    let package = package_crate(&root.join("package-target"));

    for file in [
        "LICENSE",
        "README.md",
        "CHANGELOG.md",
        "mutarust.yml.example",
        "docs/config.md",
        "docs/cli.md",
        "docs/install.md",
        "docs/quickstart.md",
        "docs/mutators.md",
        "docs/json-outputs.md",
        "docs/custom-mutators.md",
        "docs/ci.md",
        "docs/release.md",
        "docs/glossary.md",
        "schema/mutarust.schema.json",
        "schema/report.schema.json",
        "schema/summary.schema.json",
        "schema/agentic.schema.json",
        "schema/gitlab.schema.json",
        "scripts/mutarust-bash_completion.sh",
    ] {
        assert!(
            package.join(file).is_file(),
            "the package must contain {file}"
        );
    }

    for path in [
        ".agents",
        ".serena",
        "skills-lock.json",
        "githooks",
        "docs/agents",
        "AGENTS.md",
        "CLAUDE.md",
    ] {
        assert!(
            !package.join(path).exists(),
            "the package must exclude non-user path {path}"
        );
    }

    let version = env!("CARGO_PKG_VERSION");
    let manifest = fs::read_to_string(package.join("Cargo.toml"))
        .expect("packaged Cargo.toml must be readable");
    // The dependency tables repeat keys such as `version`, so a whole-file
    // search can pass on a dependency instead of the package itself.
    let package_section = manifest_section(&manifest, "[package]");
    for required in [
        "license = \"MIT\"".to_owned(),
        "repository = \"https://github.com/quality-gates/mutarust\"".to_owned(),
        "homepage = \"https://github.com/quality-gates/mutarust\"".to_owned(),
        "documentation = \"https://quality-gates.github.io/mutarust/\"".to_owned(),
        format!("version = \"{version}\""),
        "\"mutation-testing\"".to_owned(),
        "\"testing\"".to_owned(),
        "\"rust\"".to_owned(),
        "\"development-tools::testing\"".to_owned(),
        "\"command-line-utilities\"".to_owned(),
    ] {
        assert!(
            package_section.contains(&required),
            "the packaged [package] metadata must include {required}"
        );
    }

    let changelog = fs::read_to_string(package.join("CHANGELOG.md"))
        .expect("packaged CHANGELOG.md must be readable");
    assert!(
        changelog.contains(&format!("## {version}")),
        "the packaged change log must record the {version} release"
    );

    // A file named LICENSE can hold any text. The manifest declares MIT, so the
    // packaged file must carry the MIT terms and the copyright line.
    let license =
        fs::read_to_string(package.join("LICENSE")).expect("packaged LICENSE must be readable");
    for required in [
        "MIT License",
        "Copyright (c)",
        "Permission is hereby granted, free of charge, to any person obtaining a copy",
        "THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND",
    ] {
        assert!(
            license.contains(required),
            "the packaged LICENSE must contain the MIT text {required}"
        );
    }
}

/// Returns the lines of one top-level Cargo manifest table, without its header.
fn manifest_section<'a>(manifest: &'a str, header: &str) -> &'a str {
    let body = manifest
        .split_once(&format!("\n{header}\n"))
        .unwrap_or_else(|| panic!("the packaged manifest must have a {header} table"))
        .1;
    match body.find("\n[") {
        Some(end) => &body[..end],
        None => body,
    }
}

#[test]
fn installed_command_classifies_killed_and_escaped_mutants() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let user_target = root.join("user-target");

    let sequential = Command::new(command_path(&install))
        .args(["--workers", "1"])
        .arg(&source)
        .current_dir(&*root)
        .env("CARGO_TARGET_DIR", &user_target)
        .output()
        .expect("installed mutarust must start");
    let parallel = Command::new(command_path(&install))
        .args(["--workers", "2"])
        .arg(&source)
        .current_dir(&*root)
        .env("CARGO_TARGET_DIR", &user_target)
        .output()
        .expect("installed mutarust must start");

    assert!(
        sequential.status.success(),
        "sequential mutation run must succeed"
    );
    assert!(
        parallel.status.success(),
        "parallel mutation run must succeed"
    );
    let sequential_stdout =
        String::from_utf8(sequential.stdout).expect("sequential mutation output must be UTF-8");
    let parallel_stdout =
        String::from_utf8(parallel.stdout).expect("parallel mutation output must be UTF-8");
    assert!(
        parallel_stdout.contains("killed ") && parallel_stdout.contains("escaped "),
        "one mutant must be killed and one must escape: {parallel_stdout}"
    );
    assert!(
        parallel_stdout.contains("Killed: 1") && parallel_stdout.contains("Escaped: 1"),
        "the final counts must use mutation result terms: {parallel_stdout}"
    );
    assert_eq!(
        parallel_stdout, sequential_stdout,
        "parallel workers must keep mutation result records and summaries in plan order"
    );
    assert_eq!(
        fs::read_to_string(source).expect("fixture source must remain readable"),
        "pub fn checked() -> bool { let value = true; value }\npub fn unchecked() -> bool { let value = true; value }\n",
        "the mutation run must not change user source"
    );
    assert!(
        !user_target.exists(),
        "the mutation run must not write Cargo output to the user target directory"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_keeps_parallel_cargo_output_out_of_result_records() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("source must be readable");
    let fake_cargo = root.join("parallel-output-cargo");
    let markers = root.join("parallel-output-markers");
    let temporary_root = root.join("parallel-output-temporary");
    fs::create_dir(&markers).expect("parallel output markers must be created");
    fs::create_dir(&temporary_root).expect("parallel output root must be created");
    fs::write(
        &fake_cargo,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec '{}' \"$@\"\nfi\nif ! grep -q false checked/src/lib.rs 2>/dev/null; then\n  exit 0\nfi\nif [ \"$(grep -c false checked/src/lib.rs)\" -ne 1 ]; then\n  exit 91\nfi\ncase \" $* \" in\n  *\" --no-run \"*) exit 0 ;;\nesac\ntouch \"$MUTARUST_OUTPUT_MARKERS/$$\"\nfor _ in $(seq 1 100); do\n  [ \"$(find \"$MUTARUST_OUTPUT_MARKERS\" -type f | wc -l)\" -ge 2 ] && break\n  sleep 0.01\ndone\nif [ \"$(find \"$MUTARUST_OUTPUT_MARKERS\" -type f | wc -l)\" -ne 2 ]; then\n  exit 92\nfi\nprintf 'parallel worker output: begin'\nsleep 0.05\nprintf ': complete\\n'\nexit 1\n",
            env!("CARGO")
        ),
    )
    .expect("parallel output Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("parallel output Cargo command must be executable");

    let output = Command::new(command_path(&install))
        .args(["--workers", "2"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_OUTPUT_MARKERS", &markers)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "parallel Cargo run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("mutation output must be UTF-8");
    assert!(
        stdout.contains("Killed: 2"),
        "both concurrent Cargo workers must report complete results: {stdout}"
    );
    assert!(
        !stdout.contains("parallel worker output"),
        "concurrent Cargo output must not mix with mutation result records: {stdout}"
    );
    assert_eq!(
        fs::read_dir(&markers)
            .expect("parallel output markers must be readable")
            .count(),
        2,
        "two Cargo workers must run at the same time"
    );
    assert!(
        mutarust_temp_entries(&temporary_root).is_empty(),
        "parallel workspaces must be removed after the run"
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
}

#[test]
fn installed_command_reports_stable_evidence_and_enforces_total_score() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "mutation run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("mutation output must be UTF-8");
    let ids = stable_mutant_ids(&stdout);
    assert_eq!(
        ids,
        vec![
            "4582b234c128077507b7558eb62c337e".to_owned(),
            "c2b28e81b2cc0af0ff4a6a1225106223".to_owned(),
        ],
        "each mutant must have the Mutago-compatible stable ID: {stdout}"
    );
    assert!(
        stdout.contains("--- checked/src/lib.rs")
            && stdout.contains("+++ checked/src/lib.rs")
            && stdout.contains("@@ -")
            && stdout.contains("-pub fn unchecked() -> bool { let value = true; value }")
            && stdout.contains("+pub fn unchecked() -> bool { let value = false; value }"),
        "an escaped mutant must show a readable source diff: {stdout}"
    );
    assert!(
        stdout.contains("Killed: 1")
            && stdout.contains("Escaped: 1")
            && stdout.contains("Errored: 0")
            && stdout.contains("Not covered: 0")
            && stdout.contains("Skipped: 0")
            && stdout.contains("Mutation score: 50.00%")
            && stdout.contains("Per-mutator results:")
            && stdout.contains("conditional/bool-literal"),
        "the summary must show result counts, score, and mutator results: {stdout}"
    );

    let original = fs::read_to_string(&source).expect("fixture source must remain readable");
    fs::write(&source, format!("\n{original}")).expect("line-only source edit must be written");
    let line_shifted = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start after a line-only edit");
    assert!(
        line_shifted.status.success(),
        "line-shifted mutation run must succeed: {}",
        String::from_utf8_lossy(&line_shifted.stderr)
    );
    assert_eq!(
        stable_mutant_ids(&stdout),
        stable_mutant_ids(
            &String::from_utf8(line_shifted.stdout)
                .expect("line-shifted mutation output must be UTF-8")
        ),
        "a line-only edit must not change stable mutant IDs"
    );

    let no_diffs = Command::new(command_path(&install))
        .arg("--no-diffs")
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start without diffs");
    assert!(
        no_diffs.status.success(),
        "no-diffs mutation run must succeed: {}",
        String::from_utf8_lossy(&no_diffs.stderr)
    );
    let no_diffs_stdout =
        String::from_utf8(no_diffs.stdout).expect("no-diffs mutation output must be UTF-8");
    assert!(
        no_diffs_stdout.contains("escaped ")
            && !no_diffs_stdout.contains("--- checked/src/lib.rs")
            && !no_diffs_stdout.contains("@@ -"),
        "--no-diffs must keep the escaped state and hide the source diff: {no_diffs_stdout}"
    );

    let failed_gate = Command::new(command_path(&install))
        .args(["--min-msi", "51"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with a failing score gate");
    assert_eq!(
        failed_gate.status.code(),
        Some(4),
        "a failed total-score gate must return exit value 4: {}",
        String::from_utf8_lossy(&failed_gate.stderr)
    );

    let passed_gate = Command::new(command_path(&install))
        .args(["--min-msi", "50"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with a passing score gate");
    assert!(
        passed_gate.status.success(),
        "a passed total-score gate must return exit value 0: {}",
        String::from_utf8_lossy(&passed_gate.stderr)
    );

    let selected_id = ids.first().expect("a mutant ID must exist");
    let one_mutant = Command::new(command_path(&install))
        .args(["--run-mutant-id", selected_id, "--min-msi", "100"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for one mutant");
    assert!(
        one_mutant.status.success(),
        "one-mutant execution must ignore unrelated score gates: {}",
        String::from_utf8_lossy(&one_mutant.stderr)
    );
    let one_mutant_stdout =
        String::from_utf8(one_mutant.stdout).expect("one-mutant output must be UTF-8");
    assert!(
        one_mutant_stdout.matches("  ID: ").count() == 1
            && !one_mutant_stdout.contains("Killed:")
            && !one_mutant_stdout.contains("Mutation score:")
            && !one_mutant_stdout.contains("Per-mutator results:"),
        "one-mutant execution must show one evidence result without a summary or score gate: {one_mutant_stdout}"
    );
}

#[test]
fn installed_command_writes_html_and_agentic_reports() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let config = fixture.join("mutarust.yml");
    fs::write(
        &config,
        "html_output: true\nenable_mutators:\n  - conditional/bool-literal\n",
    )
    .expect("html report configuration must be written");
    let html_report = fixture.join("mutarust-report.html");
    let agentic_report = fixture.join("mutarust-agentic.json");

    let without_reports = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start without html or agentic options");
    assert!(
        without_reports.status.success(),
        "a run without report options must succeed: {}",
        String::from_utf8_lossy(&without_reports.stderr)
    );
    assert!(
        !html_report.exists() && !agentic_report.exists(),
        "html and agentic reports must be written only when enabled"
    );

    let output = Command::new(command_path(&install))
        .args([
            "--config",
            config.to_str().expect("config path must be UTF-8"),
            "--logger-agentic-json",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with html and agentic reports");
    assert!(
        output.status.success(),
        "html and agentic report run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let html = fs::read_to_string(&html_report).expect("html report must be readable");
    assert!(
        html.contains("<!DOCTYPE html>"),
        "html must be a document: {html}"
    );
    assert!(
        html.contains("Total Mutants"),
        "html must show run counts: {html}"
    );
    assert!(
        html.contains("Mutation score"),
        "html must show total score: {html}"
    );
    assert!(
        html.contains("Covered-code mutation score"),
        "html must show covered score: {html}"
    );
    assert!(
        html.contains("Per-mutator results") && html.contains("conditional/bool-literal"),
        "html must show per-mutator results: {html}"
    );
    assert!(
        html.contains("checked/src/lib.rs") && html.contains("Diff:"),
        "html must show escaped-mutant evidence: {html}"
    );
    assert!(
        !html.contains("http://") && !html.contains("https://") && !html.contains("<link "),
        "html must not load external assets: {html}"
    );

    let agentic = read_json_object(&agentic_report);
    assert!(
        agentic["generated_at"]
            .as_str()
            .expect("generated_at")
            .ends_with('Z'),
        "agentic report must include generation time: {agentic}"
    );
    assert_eq!(agentic["msi"], 0.5);
    assert_eq!(agentic["escaped_count"], 1);
    assert!(
        agentic["reminder"]
            .as_str()
            .expect("reminder")
            .contains("public API"),
        "agentic report must include an interpretation reminder: {agentic}"
    );
    let mutant = &agentic["mutants"][0];
    assert_eq!(mutant["file"], "checked/src/lib.rs");
    assert_eq!(mutant["line"], 2);
    assert_eq!(mutant["mutator"], "conditional/bool-literal");
    assert!(
        mutant["id"]
            .as_str()
            .expect("id")
            .chars()
            .all(|ch| ch.is_ascii_hexdigit()),
        "escaped mutant must include a stable ID: {mutant}"
    );
    assert!(
        mutant["diff"]
            .as_str()
            .expect("diff")
            .contains("checked/src/lib.rs"),
        "escaped mutant must include a diff: {mutant}"
    );
    assert_eq!(mutant["context_start_line"], 1);
    assert!(
        mutant["context_lines"]
            .as_array()
            .expect("context_lines")
            .iter()
            .any(|line| line.as_str().unwrap_or_default().contains("unchecked")),
        "escaped mutant must include source context: {mutant}"
    );
    assert!(
        mutant["test_files"]
            .as_array()
            .expect("test_files")
            .iter()
            .any(|path| path == "checked/tests/mutation.rs"),
        "escaped mutant must include nearby test files: {mutant}"
    );
    assert!(
        mutant["description"]
            .as_str()
            .expect("description")
            .contains("Changes:")
            || mutant["description"]
                .as_str()
                .expect("description")
                .contains("boolean"),
        "escaped mutant must include a description: {mutant}"
    );
    assert!(
        mutant["kill_hint"]
            .as_str()
            .expect("kill_hint")
            .contains("test"),
        "escaped mutant must include a test hint: {mutant}"
    );
    validate_agentic_report_schema(&agentic);

    let empty_config = fixture.join("empty-html-agentic.yml");
    fs::write(
        &empty_config,
        "html_output: true\nenable_mutators:\n  - conditional/bool-literal\nignore_source_lines:\n  - '.*'\n",
    )
    .expect("empty report configuration must be written");
    let _ = fs::remove_file(&html_report);
    let _ = fs::remove_file(&agentic_report);
    let empty_output = Command::new(command_path(&install))
        .args([
            "--config",
            empty_config.to_str().expect("config path must be UTF-8"),
            "--logger-agentic-json",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for empty html and agentic reports");
    assert!(
        empty_output.status.success(),
        "empty html and agentic report run must succeed: {}",
        String::from_utf8_lossy(&empty_output.stderr)
    );
    let empty_html = fs::read_to_string(&html_report).expect("empty html report must be readable");
    assert!(
        empty_html.contains("No escaped mutants."),
        "empty html report must stay self-contained: {empty_html}"
    );
    let empty_agentic = read_json_object(&agentic_report);
    assert_eq!(empty_agentic["escaped_count"], 0);
    assert!(
        empty_agentic["mutants"]
            .as_array()
            .expect("mutants")
            .is_empty()
    );
    validate_agentic_report_schema(&empty_agentic);
}

#[test]
fn installed_command_writes_agentic_context_for_targets_outside_the_current_directory() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let config = fixture.join("mutarust.yml");
    fs::write(&config, "enable_mutators:\n  - conditional/bool-literal\n")
        .expect("agentic report configuration must be written");
    let agentic_report = root.join("mutarust-agentic.json");

    let output = Command::new(command_path(&install))
        .args([
            "--config",
            config.to_str().expect("config path must be UTF-8"),
            "--logger-agentic-json",
        ])
        .arg(&source)
        .current_dir(&*root)
        .output()
        .expect("installed mutarust must start for a target outside the current directory");
    assert!(
        output.status.success(),
        "a run from outside the target workspace must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let agentic = read_json_object(&agentic_report);
    assert_eq!(agentic["escaped_count"], 1);
    let mutant = &agentic["mutants"][0];
    assert_eq!(mutant["file"], "checked/src/lib.rs");
    assert!(
        mutant["context_start_line"]
            .as_u64()
            .expect("context_start_line")
            > 0,
        "escaped mutant must include a positive context start line: {mutant}"
    );
    assert!(
        mutant["context_lines"]
            .as_array()
            .expect("context_lines")
            .iter()
            .any(|line| line.as_str().unwrap_or_default().contains("unchecked")),
        "escaped mutant must include source context for a target outside the current directory: {mutant}"
    );
    assert!(
        mutant["test_files"]
            .as_array()
            .expect("test_files")
            .iter()
            .any(|path| path == "checked/tests/mutation.rs"),
        "escaped mutant must include nearby test files for a target outside the current directory: {mutant}"
    );
    validate_agentic_report_schema(&agentic);
}

#[test]
fn installed_command_emits_github_and_gitlab_ci_results() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let config = fixture.join("mutarust.yml");
    fs::write(&config, "enable_mutators:\n  - conditional/bool-literal\n")
        .expect("CI report configuration must be written");
    let report_config = fixture.join("ci-report.yml");
    fs::write(
        &report_config,
        "json_output: true\nenable_mutators:\n  - conditional/bool-literal\n",
    )
    .expect("CI JSON report configuration must be written");
    let gitlab_report = fixture.join("mutarust-gitlab.json");
    let full_report = fixture.join("report.json");

    let without_ci = Command::new(command_path(&install))
        .args([
            "--config",
            config.to_str().expect("config path must be UTF-8"),
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start without CI loggers");
    assert!(
        without_ci.status.success(),
        "a run without CI loggers must succeed: {}",
        String::from_utf8_lossy(&without_ci.stderr)
    );
    let without_stdout =
        String::from_utf8(without_ci.stdout).expect("stdout without CI loggers must be UTF-8");
    assert!(
        !without_stdout.contains("::warning ") && !gitlab_report.exists(),
        "CI results must be written only when enabled"
    );

    let output = Command::new(command_path(&install))
        .args([
            "--config",
            report_config
                .to_str()
                .expect("report config path must be UTF-8"),
            "--logger-github",
            "--logger-gitlab",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with CI loggers");
    assert!(
        output.status.success(),
        "CI logger run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("CI logger stdout must be UTF-8");
    let warnings = stdout
        .lines()
        .filter(|line| line.starts_with("::warning "))
        .collect::<Vec<_>>();
    assert_eq!(
        warnings.len(),
        1,
        "GitHub output must warn only for escaped mutants: {stdout}"
    );
    let warning = warnings[0];
    assert!(
        warning.contains("file=checked/src/lib.rs")
            && warning.contains("line=2")
            && warning.contains("title=Mutant escaped (conditional/bool-literal)")
            && warning.contains("::Escaped mutation at checked/src/lib.rs:2"),
        "GitHub annotation must use repository-relative paths and correct lines: {warning}"
    );

    let gitlab = read_json_array(&gitlab_report);
    assert_eq!(
        gitlab
            .as_array()
            .expect("GitLab report must be an array")
            .len(),
        1,
        "GitLab report must list one escaped mutant: {gitlab}"
    );
    let finding = &gitlab[0];
    assert_eq!(finding["type"], "issue");
    assert_eq!(finding["check_name"], "conditional/bool-literal");
    assert_eq!(finding["severity"], "minor");
    assert_eq!(finding["location"]["path"], "checked/src/lib.rs");
    assert_eq!(finding["location"]["lines"]["begin"], 2);
    assert!(
        finding["description"]
            .as_str()
            .expect("description")
            .contains("Escaped mutant (conditional/bool-literal) at checked/src/lib.rs:2"),
        "GitLab description must name the escaped mutant: {finding}"
    );
    let fingerprint = finding["fingerprint"]
        .as_str()
        .expect("fingerprint")
        .to_owned();
    let full = read_json_object(&full_report);
    assert_eq!(
        fingerprint,
        full["escaped"][0]["id"].as_str().expect("escaped id"),
        "GitLab fingerprint must match the stable escaped mutant ID: {finding}"
    );
    validate_gitlab_report_schema(&gitlab);

    let special = fixture.join("checked").join("src").join("a%b,c:d.rs");
    fs::write(
        &special,
        "pub fn special() -> bool { let value = true; value }\n",
    )
    .expect("special-character source must be written");
    let special_output = Command::new(command_path(&install))
        .args([
            "--config",
            config.to_str().expect("config path must be UTF-8"),
            "--logger-github",
            "--exec",
            "false",
        ])
        .arg(&special)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for special-character annotations");
    assert!(
        special_output.status.success(),
        "special-character annotation run must succeed: {}",
        String::from_utf8_lossy(&special_output.stderr)
    );
    let special_stdout =
        String::from_utf8(special_output.stdout).expect("special stdout must be UTF-8");
    let special_warning = special_stdout
        .lines()
        .find(|line| line.starts_with("::warning "))
        .expect("special-character source must emit a GitHub warning");
    assert!(
        special_warning.contains("file=checked/src/a%25b%2Cc%3Ad.rs")
            && special_warning.contains("::Escaped mutation at checked/src/a%25b,c:d.rs:1"),
        "special characters in GitHub annotations must be escaped: {special_warning}"
    );
    let _ = fs::remove_file(&special);

    let empty_config = fixture.join("empty-ci.yml");
    fs::write(
        &empty_config,
        "enable_mutators:\n  - conditional/bool-literal\nignore_source_lines:\n  - '.*'\n",
    )
    .expect("empty CI configuration must be written");
    let _ = fs::remove_file(&gitlab_report);
    let empty_output = Command::new(command_path(&install))
        .args([
            "--config",
            empty_config.to_str().expect("config path must be UTF-8"),
            "--logger-github",
            "--logger-gitlab",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for empty CI output");
    assert!(
        empty_output.status.success(),
        "empty CI run must succeed: {}",
        String::from_utf8_lossy(&empty_output.stderr)
    );
    let empty_stdout =
        String::from_utf8(empty_output.stdout).expect("empty CI stdout must be UTF-8");
    assert!(
        !empty_stdout.contains("::warning "),
        "a no-mutant run must emit no GitHub warnings: {empty_stdout}"
    );
    let empty_gitlab = read_json_array(&gitlab_report);
    assert_eq!(
        empty_gitlab
            .as_array()
            .expect("empty GitLab report must be an array"),
        &Vec::<serde_json::Value>::new()
    );
    validate_gitlab_report_schema(&empty_gitlab);

    let no_escape_config = fixture.join("no-escape-ci.yml");
    fs::write(
        &no_escape_config,
        "enable_mutators:\n  - conditional/bool-literal\n",
    )
    .expect("no-escape CI configuration must be written");
    let _ = fs::remove_file(&gitlab_report);
    let no_escape_output = Command::new(command_path(&install))
        .args([
            "--config",
            no_escape_config
                .to_str()
                .expect("no-escape config path must be UTF-8"),
            "--match",
            "^checked$",
            "--logger-github",
            "--logger-gitlab",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for no-escape CI output");
    assert!(
        no_escape_output.status.success(),
        "no-escape CI run must succeed: {}",
        String::from_utf8_lossy(&no_escape_output.stderr)
    );
    let no_escape_stdout =
        String::from_utf8(no_escape_output.stdout).expect("no-escape CI stdout must be UTF-8");
    assert!(
        !no_escape_stdout.contains("::warning "),
        "a no-escape run must emit no GitHub warnings: {no_escape_stdout}"
    );
    let no_escape_gitlab = read_json_array(&gitlab_report);
    assert_eq!(
        no_escape_gitlab
            .as_array()
            .expect("no-escape GitLab report must be an array"),
        &Vec::<serde_json::Value>::new()
    );
    validate_gitlab_report_schema(&no_escape_gitlab);

    let git_fixture = git_mutation_fixture(&root, "ci-changed-lines", "main");
    write_git_source(
        &git_fixture,
        "src/lib.rs",
        "pub fn kept() -> bool { let value = true; value }\npub fn changed() -> bool { let value = true; value }\n",
    );
    fs::create_dir_all(git_fixture.join("tests")).expect("Git CI tests must be created");
    fs::write(
        git_fixture.join("tests").join("mutation.rs"),
        "#[test]\nfn detects_kept() {\n    assert!(ci_changed_lines::kept());\n}\n",
    )
    .expect("Git CI test must be written");
    commit_all(&git_fixture, "base");
    run_git(&git_fixture, &["switch", "-c", "feature"]);
    write_git_source(
        &git_fixture,
        "src/lib.rs",
        "pub fn kept() -> bool { let value = true; value }\npub fn changed() -> bool { let value = false; value }\n",
    );
    let changed_source = git_fixture.join("src").join("lib.rs");
    let changed_config = git_fixture.join("mutarust.yml");
    fs::write(
        &changed_config,
        "enable_mutators:\n  - conditional/bool-literal\n",
    )
    .expect("changed-line CI configuration must be written");
    let changed_gitlab = git_fixture.join("mutarust-gitlab.json");
    let changed_output = Command::new(command_path(&install))
        .args([
            "--config",
            changed_config
                .to_str()
                .expect("changed config path must be UTF-8"),
            "--git-diff-lines",
            "--git-diff-base",
            "main",
            "--logger-github",
            "--logger-gitlab",
            "--exec",
            "false",
        ])
        .arg(&changed_source)
        .current_dir(&git_fixture)
        .output()
        .expect("installed mutarust must start for changed-line CI output");
    assert!(
        changed_output.status.success(),
        "changed-line CI run must succeed: {}",
        String::from_utf8_lossy(&changed_output.stderr)
    );
    let changed_stdout =
        String::from_utf8(changed_output.stdout).expect("changed-line stdout must be UTF-8");
    let changed_warnings = changed_stdout
        .lines()
        .filter(|line| line.starts_with("::warning "))
        .collect::<Vec<_>>();
    assert_eq!(
        changed_warnings.len(),
        1,
        "changed-line runs must report only selected-scope findings: {changed_stdout}"
    );
    assert!(
        changed_warnings[0].contains("line=2"),
        "changed-line GitHub finding must use the changed line: {}",
        changed_warnings[0]
    );
    let changed_findings = read_json_array(&changed_gitlab);
    assert_eq!(
        changed_findings
            .as_array()
            .expect("changed GitLab report must be an array")
            .len(),
        1
    );
    assert_eq!(changed_findings[0]["location"]["lines"]["begin"], 2);
    assert_eq!(changed_findings[0]["location"]["path"], "src/lib.rs");
}

#[test]
fn installed_command_writes_full_and_compact_json_reports() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let config = fixture.join("mutarust.yml");
    fs::write(
        &config,
        "json_output: true\nenable_mutators:\n  - conditional/bool-literal\n",
    )
    .expect("report configuration must be written");
    let full_report = fixture.join("report.json");
    let compact_summary = fixture.join("mutarust-summary.json");

    let without_reports = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start without report options");
    assert!(
        without_reports.status.success(),
        "a run without report options must succeed: {}",
        String::from_utf8_lossy(&without_reports.stderr)
    );
    assert!(
        !full_report.exists() && !compact_summary.exists(),
        "reports must be written only when enabled"
    );

    let output = Command::new(command_path(&install))
        .args([
            "--config",
            config.to_str().expect("config path must be UTF-8"),
            "--logger-summary-json",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with JSON reports");
    assert!(
        output.status.success(),
        "JSON report run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let full = read_json_object(&full_report);
    assert_eq!(full["metadata"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(full["metadata"]["hasCoverage"], false);
    assert_eq!(full["metadata"]["oneMutant"], false);
    assert_eq!(full["stats"]["totalMutantsCount"], 2);
    assert_eq!(full["stats"]["killedCount"], 1);
    assert_eq!(full["stats"]["escapedCount"], 1);
    assert_eq!(full["stats"]["msi"], 0.5);
    assert_eq!(full["stats"]["coveredCodeMsi"], 0.0);
    assert!(full["stats"]["msi"].as_f64().expect("msi") <= 1.0);
    assert_eq!(
        full["killed"][0]["mutator"]["originalFilePath"],
        "checked/src/lib.rs"
    );
    assert_eq!(full["killed"][0]["mutator"]["originalStartLine"], 1);
    assert_eq!(
        full["escaped"][0]["mutator"]["originalFilePath"],
        "checked/src/lib.rs"
    );
    assert_eq!(full["escaped"][0]["mutator"]["originalStartLine"], 2);
    let ids = [
        full["killed"][0]["id"]
            .as_str()
            .expect("killed id")
            .to_owned(),
        full["escaped"][0]["id"]
            .as_str()
            .expect("escaped id")
            .to_owned(),
    ];
    assert!(
        ids.contains(&"4582b234c128077507b7558eb62c337e".to_owned())
            && ids.contains(&"c2b28e81b2cc0af0ff4a6a1225106223".to_owned()),
        "full report must include stable mutant IDs: {full}"
    );
    assert!(
        full["escaped"][0]["diff"]
            .as_str()
            .expect("escaped diff")
            .contains("checked/src/lib.rs"),
        "full report diffs must keep repository-relative paths: {full}"
    );
    assert!(
        full["mutatorStats"]
            .as_array()
            .expect("mutatorStats")
            .iter()
            .any(|entry| entry["name"] == "conditional/bool-literal"),
        "full report must include mutator stats: {full}"
    );
    validate_full_report_schema(&full);
    validate_compact_summary_schema(&full["stats"]);

    let summary = read_json_object(&compact_summary);
    assert_eq!(summary["totalMutantsCount"], 2);
    assert_eq!(summary["killedCount"], 1);
    assert_eq!(summary["escapedCount"], 1);
    assert_eq!(summary["msi"], 0.5);
    assert_eq!(summary["coveredCodeMsi"], 0.0);
    validate_compact_summary_schema(&summary);

    let empty_config = fixture.join("empty-report.yml");
    fs::write(
        &empty_config,
        "json_output: true\nenable_mutators:\n  - conditional/bool-literal\nignore_source_lines:\n  - '.*'\n",
    )
    .expect("empty-run configuration must be written");
    let empty_run = Command::new(command_path(&install))
        .args([
            "--config",
            empty_config.to_str().expect("config path must be UTF-8"),
            "--logger-summary-json",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for an empty report run");
    assert!(
        empty_run.status.success(),
        "empty report run must succeed: {}",
        String::from_utf8_lossy(&empty_run.stderr)
    );
    let empty = read_json_object(&full_report);
    assert_eq!(empty["stats"]["totalMutantsCount"], 0);
    assert_eq!(empty["stats"]["msi"], 0.0);
    assert!(empty["escaped"].as_array().expect("escaped").is_empty());
    assert!(empty["killed"].as_array().expect("killed").is_empty());
    assert!(empty["errored"].as_array().expect("errored").is_empty());
    assert!(empty.get("notCovered").is_none());
    assert!(empty.get("generated").is_none());
    validate_full_report_schema(&empty);

    let selected_id = "4582b234c128077507b7558eb62c337e";
    let one_mutant = Command::new(command_path(&install))
        .args([
            "--config",
            config.to_str().expect("config path must be UTF-8"),
            "--logger-summary-json",
            "--run-mutant-id",
            selected_id,
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for one-mutant reports");
    assert!(
        one_mutant.status.success(),
        "one-mutant report run must succeed: {}",
        String::from_utf8_lossy(&one_mutant.stderr)
    );
    let one = read_json_object(&full_report);
    assert_eq!(one["metadata"]["oneMutant"], true);
    assert_eq!(one["stats"]["totalMutantsCount"], 1);
    let one_ids = report_mutant_ids(&one);
    assert_eq!(one_ids, vec![selected_id.to_owned()]);
    validate_full_report_schema(&one);

    let coverage_fixture = write_coverage_fixture(&root);
    let coverage_source = coverage_fixture.join("checked").join("src").join("lib.rs");
    let coverage_config = coverage_fixture.join("mutarust.yml");
    fs::write(
        &coverage_config,
        "json_output: true\nenable_mutators:\n  - conditional/bool-literal\n",
    )
    .expect("coverage report configuration must be written");
    let coverage_report = coverage_fixture.join("report.json");
    let fake_cargo = root.join("json-report-coverage-cargo");
    let temporary_root = root.join("json-report-coverage-temporary");
    fs::create_dir(&temporary_root).expect("coverage temporary root must be created");
    write_json_report_coverage_cargo(&fake_cargo);
    let coverage_run = Command::new(command_path(&install))
        .args([
            "--config",
            coverage_config
                .to_str()
                .expect("coverage config path must be UTF-8"),
            "--logger-summary-json",
            "--coverage",
            "--per-test",
            "--workers",
            "1",
        ])
        .arg(&coverage_source)
        .current_dir(&coverage_fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_COVERAGE_SOURCE", &coverage_source)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must start for coverage reports");
    assert!(
        coverage_run.status.success(),
        "coverage report run must succeed: {}",
        String::from_utf8_lossy(&coverage_run.stderr)
    );
    let covered = read_json_object(&coverage_report);
    assert_eq!(covered["metadata"]["hasCoverage"], true);
    assert_eq!(covered["stats"]["notCoveredCount"], 1);
    assert_eq!(covered["stats"]["killedCount"], 1);
    assert_eq!(covered["stats"]["escapedCount"], 1);
    assert_eq!(covered["stats"]["msi"], 1.0 / 3.0);
    assert_eq!(covered["stats"]["coveredCodeMsi"], 0.5);
    assert_eq!(
        covered["notCovered"].as_array().expect("notCovered").len(),
        1
    );
    assert_eq!(
        covered["notCovered"][0]["mutator"]["originalFilePath"],
        "checked/src/lib.rs"
    );
    assert_eq!(covered["notCovered"][0]["mutator"]["originalStartLine"], 3);
    validate_full_report_schema(&covered);
    validate_compact_summary_schema(&read_json_object(
        &coverage_fixture.join("mutarust-summary.json"),
    ));

    let baseline = fixture.join("mutarust-baseline.json");
    let _ = fs::remove_file(&full_report);
    let _ = fs::remove_file(&compact_summary);
    let baseline_update = Command::new(command_path(&install))
        .args([
            "--config",
            config.to_str().expect("config path must be UTF-8"),
            "--logger-summary-json",
            "--baseline",
            baseline.to_str().expect("baseline path must be UTF-8"),
            "--update-baseline",
            "--exec",
            "false",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start for baseline report form");
    assert!(
        baseline_update.status.success(),
        "baseline update must succeed: {}",
        String::from_utf8_lossy(&baseline_update.stderr)
    );
    assert!(
        baseline.exists() && !full_report.exists() && !compact_summary.exists(),
        "baseline update must write the baseline and must not write JSON reports"
    );
}

fn write_json_report_coverage_cargo(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    // Match the coverage smoke harness: normal map leaves line 3 uncovered and
    // per-test maps cover only the matching test for lines 1 and 2.
    fs::write(
        path,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\nif [ \"$1\" = \"llvm-cov\" ]; then\n  output=\n  while [ \"$#\" -gt 0 ]; do\n    if [ \"$1\" = \"--output-path\" ]; then\n      output=$2\n      break\n    fi\n    shift\n  done\n  case \" $* \" in\n    *\" --exact detects_detected \"*) data='DA:1,1' ;;\n    *\" --exact detects_escaped \"*) data='DA:2,1' ;;\n    *) data='DA:1,1\\nDA:2,1\\nDA:3,0' ;;\n  esac\n  printf 'SF:%s\\n%b\\nend_of_record\\n' \"$MUTARUST_COVERAGE_SOURCE\" \"$data\" > \"$output\"\n  exit 0\nfi\ncase \" $* \" in\n  *\" --list \"*) printf 'detects_detected: test\\ndetects_escaped: test\\n'; exit 0 ;;\nesac\nif ! grep -q false checked/src/lib.rs 2>/dev/null; then\n  exit 0\nfi\nif grep -q 'pub fn detected() -> bool { let value = false; value }' checked/src/lib.rs; then\n  mutant=detected\nelif grep -q 'pub fn escaped() -> bool { let value = false; value }' checked/src/lib.rs; then\n  mutant=escaped\nelif grep -q 'pub fn uncovered() -> bool { let value = false; value }' checked/src/lib.rs; then\n  mutant=uncovered\nelse\n  exit 94\nfi\ncase \" $* \" in\n  *\" --no-run \"*) exit 0 ;;\n  *\" --exact detects_detected \"*) exit 1 ;;\n  *\" --exact detects_escaped \"*) exit 0 ;;\n  *) exit 93 ;;\nesac\n",
    )
    .expect("coverage Cargo command must be written");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .expect("coverage Cargo command must be executable");
}

fn read_json_object(path: &Path) -> serde_json::Value {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("{} must be readable: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{} must be valid JSON: {error}\n{text}", path.display()))
}

fn read_json_array(path: &Path) -> serde_json::Value {
    let value = read_json_object(path);
    assert!(
        value.is_array(),
        "{} must be a JSON array: {value}",
        path.display()
    );
    value
}

fn validate_gitlab_report_schema(report: &serde_json::Value) {
    validate_against_published_schema(
        report,
        published_gitlab_schema(),
        "GitLab Code Quality report",
    );
}

fn published_gitlab_schema() -> serde_json::Value {
    serde_json::from_str(include_str!("../schema/gitlab.schema.json"))
        .expect("GitLab schema must be valid JSON")
}

fn report_mutant_ids(report: &serde_json::Value) -> Vec<String> {
    [
        "escaped",
        "killed",
        "skipped",
        "errored",
        "notCovered",
        "generated",
    ]
    .into_iter()
    .flat_map(|key| {
        report
            .get(key)
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|mutant| mutant["id"].as_str().map(str::to_owned))
    })
    .collect()
}

fn validate_compact_summary_schema(summary: &serde_json::Value) {
    validate_against_published_schema(summary, published_summary_schema(), "compact summary");
}

fn validate_agentic_report_schema(report: &serde_json::Value) {
    validate_against_published_schema(report, published_agentic_schema(), "agentic report");
}

fn published_agentic_schema() -> serde_json::Value {
    serde_json::from_str(include_str!("../schema/agentic.schema.json"))
        .expect("agentic schema must be valid JSON")
}

fn validate_full_report_schema(report: &serde_json::Value) {
    validate_against_published_schema(report, published_full_report_schema(), "full report");
    for key in [
        "escaped",
        "killed",
        "errored",
        "skipped",
        "notCovered",
        "generated",
    ] {
        let Some(mutants) = report.get(key) else {
            continue;
        };
        for mutant in mutants.as_array().expect("{key} must be an array") {
            let path = mutant["mutator"]["originalFilePath"]
                .as_str()
                .expect("originalFilePath");
            assert!(
                !path.is_empty() && !path.contains('\\') && !path.starts_with('/'),
                "source paths must be repository-relative with / separators: {mutant}"
            );
        }
    }
}

fn validate_against_published_schema(
    instance: &serde_json::Value,
    schema: serde_json::Value,
    label: &str,
) {
    if let Err(error) = jsonschema::validate(&schema, instance) {
        panic!("{label} must match the published schema: {error}\n{instance}");
    }
}

fn published_summary_schema() -> serde_json::Value {
    serde_json::from_str(include_str!("../schema/summary.schema.json"))
        .expect("summary schema must be valid JSON")
}

fn published_full_report_schema() -> serde_json::Value {
    let mut schema: serde_json::Value =
        serde_json::from_str(include_str!("../schema/report.schema.json"))
            .expect("report schema must be valid JSON");
    // Resolve the published relative $ref for offline validation.
    schema["properties"]["stats"] = published_summary_schema();
    schema
}

#[test]
fn installed_command_filters_result_output_by_quiet_mode_and_output_statuses() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");

    let run = |arguments: &[&str]| {
        Command::new(command_path(&install))
            .args(arguments)
            .arg(&source)
            .current_dir(&fixture)
            .output()
            .expect("installed mutarust must start")
    };
    let stdout_of = |arguments: &[&str]| {
        let output = run(arguments);
        assert!(
            output.status.success(),
            "run with {arguments:?} must succeed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("mutation output must be UTF-8")
    };

    let quiet = stdout_of(&["--quiet"]);
    assert!(
        quiet.contains("escaped ") && !quiet.contains("killed "),
        "--quiet must show only escaped mutants: {quiet}"
    );
    assert!(
        quiet.contains("Killed: 1") && quiet.contains("Escaped: 1"),
        "--quiet must still show the run summary: {quiet}"
    );

    let killed_only = stdout_of(&["--output-statuses", "k"]);
    assert!(
        killed_only.contains("killed ") && !killed_only.contains("escaped "),
        "--output-statuses k must show only killed mutants: {killed_only}"
    );

    let both = stdout_of(&["--output-statuses", "ke"]);
    assert!(
        both.contains("killed ") && both.contains("escaped "),
        "--output-statuses ke must show killed and escaped mutants: {both}"
    );

    let overrides_quiet = stdout_of(&["--quiet", "--output-statuses", "k"]);
    assert!(
        overrides_quiet.contains("killed ") && !overrides_quiet.contains("escaped "),
        "--output-statuses must override --quiet: {overrides_quiet}"
    );

    let silent_overrides = stdout_of(&["--silent", "--output-statuses", "e"]);
    assert!(
        !silent_overrides.contains("killed ") && !silent_overrides.contains("escaped "),
        "--silent must override --output-statuses: {silent_overrides}"
    );
    assert!(
        silent_overrides.contains("Killed: 1") && silent_overrides.contains("Escaped: 1"),
        "--silent must still show the run summary: {silent_overrides}"
    );

    let quiet_no_diffs = stdout_of(&["--quiet", "--no-diffs"]);
    assert!(
        quiet_no_diffs.contains("escaped ") && !quiet_no_diffs.contains("@@ -"),
        "--no-diffs must still hide the diff of a visible escaped mutant: {quiet_no_diffs}"
    );

    let statuses_no_diffs = stdout_of(&["--output-statuses", "e", "--no-diffs"]);
    assert!(
        statuses_no_diffs.contains("escaped ") && !statuses_no_diffs.contains("@@ -"),
        "--no-diffs must combine with --output-statuses: {statuses_no_diffs}"
    );

    for (arguments, error) in [
        (
            vec!["--output-statuses", ""],
            "--output-statuses requires only these letters",
        ),
        (
            vec!["--output-statuses", "z"],
            "--output-statuses requires only these letters",
        ),
        (
            vec!["--output-statuses", "k", "--output-statuses", "e"],
            "--output-statuses can be supplied only once",
        ),
    ] {
        let output = run(&arguments);
        assert_eq!(
            output.status.code(),
            Some(3),
            "invalid --output-statuses value must be rejected: {arguments:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(error),
            "--output-statuses error must explain the problem: {arguments:?}"
        );
    }
}

#[test]
fn installed_command_reports_verbose_and_debug_diagnostics_without_secrets() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let secret_value = "sekrit-token-value-should-not-leak";

    let plain = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .env("MUTARUST_TEST_SECRET", secret_value)
        .output()
        .expect("installed mutarust must start");
    assert!(plain.status.success());
    let plain_stdout = String::from_utf8(plain.stdout).expect("plain output must be UTF-8");
    assert!(
        !plain_stdout.contains("Mutate ") && !plain_stdout.contains("Running with"),
        "a plain run must not show verbose diagnostics: {plain_stdout}"
    );
    assert!(
        !plain_stdout.contains('\r') && !plain_stdout.contains('\u{1b}'),
        "non-terminal output must contain no terminal control sequences: {plain_stdout:?}"
    );
    let plain_stderr = String::from_utf8_lossy(&plain.stderr);
    assert!(
        !plain_stderr.contains('\r') && !plain_stderr.contains('\u{1b}'),
        "non-terminal standard error must contain no terminal control sequences: {plain_stderr}"
    );

    let verbose = Command::new(command_path(&install))
        .args(["--verbose", "--workers", "1"])
        .arg(&source)
        .current_dir(&fixture)
        .env("MUTARUST_TEST_SECRET", secret_value)
        .output()
        .expect("installed mutarust must start with --verbose");
    assert!(
        verbose.status.success(),
        "verbose run must succeed: {}",
        String::from_utf8_lossy(&verbose.stderr)
    );
    let verbose_stdout = String::from_utf8(verbose.stdout).expect("verbose output must be UTF-8");
    assert!(
        verbose_stdout.contains("Mutate ")
            && verbose_stdout.contains("at line")
            && verbose_stdout.contains("Running with 1 parallel worker(s)"),
        "--verbose must show the mutated source, line, and worker count: {verbose_stdout}"
    );
    assert!(
        !verbose_stdout.contains("Mutator conditional/bool-literal")
            && !verbose_stdout.contains("Result "),
        "--verbose without --debug must not show mutator or per-result debug lines: {verbose_stdout}"
    );
    assert!(
        !verbose_stdout.contains(secret_value) && !verbose_stdout.contains("MUTARUST_TEST_SECRET"),
        "--verbose must never print inherited environment values: {verbose_stdout}"
    );

    let debug = Command::new(command_path(&install))
        .args([
            "--debug",
            "--workers",
            "1",
            "--test-flags",
            "--package mutation-checked",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .env("MUTARUST_TEST_SECRET", secret_value)
        .output()
        .expect("installed mutarust must start with --debug");
    assert!(
        debug.status.success(),
        "debug run must succeed: {}",
        String::from_utf8_lossy(&debug.stderr)
    );
    let debug_stdout = String::from_utf8(debug.stdout).expect("debug output must be UTF-8");
    assert!(
        debug_stdout.contains("Mutate ")
            && debug_stdout.contains("Running with 1 parallel worker(s)")
            && debug_stdout.contains("Mutator conditional/bool-literal")
            && debug_stdout.contains("Run cargo test --package mutation-checked")
            && debug_stdout.contains("Result "),
        "--debug must show the documented mutation, mutator, command, and result details: {debug_stdout}"
    );
    assert!(
        !debug_stdout.contains(secret_value) && !debug_stdout.contains("MUTARUST_TEST_SECRET"),
        "--debug must never print inherited environment values: {debug_stdout}"
    );

    let debug_silent = Command::new(command_path(&install))
        .args(["--debug", "--silent", "--workers", "1"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with --debug --silent");
    assert!(
        debug_silent.status.success(),
        "debug-silent run must succeed: {}",
        String::from_utf8_lossy(&debug_silent.stderr)
    );
    let debug_silent_stdout =
        String::from_utf8(debug_silent.stdout).expect("debug-silent output must be UTF-8");
    assert!(
        !debug_silent_stdout.contains("Result "),
        "--debug with --silent must not show per-mutant result lines: {debug_silent_stdout}"
    );

    let debug_quiet = Command::new(command_path(&install))
        .args(["--debug", "--quiet", "--workers", "1"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start with --debug --quiet");
    assert!(
        debug_quiet.status.success(),
        "debug-quiet run must succeed: {}",
        String::from_utf8_lossy(&debug_quiet.stderr)
    );
    let debug_quiet_stdout =
        String::from_utf8(debug_quiet.stdout).expect("debug-quiet output must be UTF-8");
    assert!(
        debug_quiet_stdout.contains("Result escaped for")
            && !debug_quiet_stdout.contains("Result killed for"),
        "--debug with --quiet must show only escaped per-mutant result lines: {debug_quiet_stdout}"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_manages_baselines_blacklists_and_one_mutant_ids() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let original = fs::read_to_string(&source).expect("fixture source must remain readable");
    let baseline = fixture.join("mutarust-baseline.json");

    let updated = Command::new(command_path(&install))
        .args([
            "--exec",
            "false",
            "--baseline",
            baseline.to_str().expect("baseline path must be UTF-8"),
            "--update-baseline",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must update a baseline");
    assert!(
        updated.status.success(),
        "baseline update must succeed: {}",
        String::from_utf8_lossy(&updated.stderr)
    );
    let baseline_text = fs::read_to_string(&baseline).expect("baseline must be written");
    assert!(
        baseline_text.contains("\"version\": 1")
            && baseline_text.contains("\"id\": \"4582b234c128077507b7558eb62c337e\"")
            && baseline_text.contains("\"id\": \"c2b28e81b2cc0af0ff4a6a1225106223\"")
            && baseline_text.contains("\"file\": \"checked/src/lib.rs\"")
            && baseline_text.contains("\"mutator\": \"conditional/bool-literal\"")
            && baseline_text.contains("\"line\": 1"),
        "the baseline must record deterministic escaped-mutant evidence: {baseline_text}"
    );
    assert!(
        !String::from_utf8_lossy(&updated.stdout).contains("Killed:"),
        "baseline update must finish before the normal summary"
    );

    let accepted = Command::new(command_path(&install))
        .args([
            "--exec",
            "false",
            "--baseline",
            baseline.to_str().expect("baseline path must be UTF-8"),
            "--fail-on-escaped",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must accept baseline escapes");
    assert!(
        accepted.status.success(),
        "known escaped mutants must pass the new-escape gate: {}",
        String::from_utf8_lossy(&accepted.stderr)
    );

    fs::write(&source, format!("// unrelated source edit\n{original}"))
        .expect("unrelated source edit must be written");
    let accepted_after_edit = Command::new(command_path(&install))
        .args([
            "--exec",
            "false",
            "--baseline",
            baseline.to_str().expect("baseline path must be UTF-8"),
            "--fail-on-escaped",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must check an edited baseline source");
    assert!(
        accepted_after_edit.status.success(),
        "an unrelated source edit must keep baseline IDs valid: {}",
        String::from_utf8_lossy(&accepted_after_edit.stderr)
    );

    fs::write(
        &source,
        format!(
            "// unrelated source edit\n{original}pub fn new_escape() -> bool {{ let value = true; value }}\n"
        ),
    )
    .expect("new escaping source must be written");
    let new_escape = Command::new(command_path(&install))
        .args([
            "--exec",
            "false",
            "--baseline",
            baseline.to_str().expect("baseline path must be UTF-8"),
            "--fail-on-escaped",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must find a new escaped mutant");
    assert_eq!(new_escape.status.code(), Some(4));
    assert!(
        String::from_utf8_lossy(&new_escape.stderr).contains("1 new mutant(s) escaped"),
        "only new escaped mutants must fail the new-escape gate: {}",
        String::from_utf8_lossy(&new_escape.stderr)
    );

    fs::write(&source, &original).expect("fixture source must be restored");
    let blacklist = fixture.join("mutarust-blacklist.txt");
    fs::write(&blacklist, "c056b4a14386291b011db5e4053d8e58\n").expect("blacklist must be written");
    let blacklisted = Command::new(command_path(&install))
        .args([
            "--exec",
            "false",
            "--blacklist",
            blacklist.to_str().expect("blacklist path must be UTF-8"),
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must apply a blacklist");
    assert!(
        blacklisted.status.success(),
        "a valid blacklist must succeed: {}",
        String::from_utf8_lossy(&blacklisted.stderr)
    );
    assert_eq!(
        stable_mutant_ids(
            &String::from_utf8(blacklisted.stdout)
                .expect("blacklisted mutation output must be UTF-8")
        ),
        vec!["c2b28e81b2cc0af0ff4a6a1225106223".to_owned()],
        "the changed-line checksum must remove its accepted mutant"
    );

    fs::write(&source, format!("// unrelated source edit\n{original}"))
        .expect("unrelated source edit must be written");
    let blacklisted_after_edit = Command::new(command_path(&install))
        .args([
            "--exec",
            "false",
            "--blacklist",
            blacklist.to_str().expect("blacklist path must be UTF-8"),
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must apply a stable blacklist");
    assert!(
        blacklisted_after_edit.status.success(),
        "an unrelated source edit must keep blacklist checksums valid: {}",
        String::from_utf8_lossy(&blacklisted_after_edit.stderr)
    );
    assert_eq!(
        stable_mutant_ids(
            &String::from_utf8(blacklisted_after_edit.stdout)
                .expect("edited blacklist mutation output must be UTF-8")
        ),
        vec!["c2b28e81b2cc0af0ff4a6a1225106223".to_owned()],
        "the blacklist checksum must use only changed source lines"
    );

    let malformed = Command::new(command_path(&install))
        .args(["--run-mutant-id", "not-an-id"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject a malformed ID");
    assert_eq!(malformed.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&malformed.stderr).contains("32-character lower-case hexadecimal"),
        "a malformed ID must have a clear diagnostic"
    );

    let unknown = Command::new(command_path(&install))
        .args(["--run-mutant-id", &"f".repeat(32)])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject an unknown ID");
    assert_eq!(unknown.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&unknown.stderr).contains("could not find mutant ID"),
        "an unknown ID must have a clear diagnostic"
    );

    let missing = Command::new(command_path(&install))
        .arg("--run-mutant-id")
        .output()
        .expect("installed mutarust must reject a missing ID");
    assert_eq!(missing.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("--run-mutant-id requires a value"),
        "a missing ID must have a clear diagnostic"
    );

    let duplicate = Command::new(command_path(&install))
        .args([
            "--run-mutant-id",
            "4582b234c128077507b7558eb62c337e",
            "--run-mutant-id",
            "c2b28e81b2cc0af0ff4a6a1225106223",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject duplicate IDs");
    assert_eq!(duplicate.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&duplicate.stderr)
            .contains("--run-mutant-id can be supplied only once"),
        "a duplicate ID must have a clear diagnostic"
    );

    let malformed_baseline = fixture.join("malformed-baseline.json");
    fs::write(&malformed_baseline, "not JSON\n").expect("malformed baseline must be written");
    let malformed_baseline_output = Command::new(command_path(&install))
        .args([
            "--baseline",
            malformed_baseline
                .to_str()
                .expect("malformed baseline path must be UTF-8"),
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject a malformed baseline");
    assert_eq!(malformed_baseline_output.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&malformed_baseline_output.stderr)
            .contains("could not parse baseline"),
        "a malformed baseline must have a clear diagnostic"
    );

    let duplicate_baseline = fixture.join("duplicate-baseline.json");
    fs::write(
        &duplicate_baseline,
        "{\"version\":1,\"mutants\":[{\"id\":\"4582b234c128077507b7558eb62c337e\",\"file\":\"checked/src/lib.rs\",\"mutator\":\"conditional/bool-literal\",\"line\":1},{\"id\":\"4582b234c128077507b7558eb62c337e\",\"file\":\"checked/src/lib.rs\",\"mutator\":\"conditional/bool-literal\",\"line\":1}]}\n",
    )
    .expect("duplicate baseline must be written");
    let duplicate_baseline_output = Command::new(command_path(&install))
        .args([
            "--baseline",
            duplicate_baseline
                .to_str()
                .expect("duplicate baseline path must be UTF-8"),
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject a duplicate baseline ID");
    assert_eq!(duplicate_baseline_output.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&duplicate_baseline_output.stderr).contains("duplicate mutant ID"),
        "a duplicate baseline ID must have a clear diagnostic"
    );

    let incomplete_update = Command::new(command_path(&install))
        .args(["--update-baseline", "--dry-run"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject an incomplete baseline update");
    assert_eq!(incomplete_update.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&incomplete_update.stderr)
            .contains("--update-baseline cannot be used with --dry-run"),
        "an incomplete baseline update must have a clear diagnostic"
    );
}

#[test]
fn installed_command_stops_when_baseline_tests_fail() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    fs::write(
        fixture.join("checked").join("tests").join("baseline.rs"),
        "#[test]\nfn fails_before_mutation() {\n    assert!(false);\n}\n",
    )
    .expect("failing baseline test must be written");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start");

    assert!(
        !output.status.success(),
        "a failed baseline must stop the mutation run"
    );
    let stdout = String::from_utf8(output.stdout).expect("mutation output must be UTF-8");
    assert!(
        stdout.is_empty(),
        "a failed baseline must not print mutant results: {stdout}"
    );
    let stderr = String::from_utf8(output.stderr).expect("mutation error output must be UTF-8");
    assert!(
        stderr.contains("clean cargo test failed") && stderr.contains("fails_before_mutation"),
        "the baseline failure must be reported: {stderr}"
    );
}

#[test]
fn installed_command_review_checks_clean_suite_without_mutants() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("other").join("src").join("lib.rs");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start");

    assert!(
        !output.status.success(),
        "a failed clean suite must stop a source with no mutants"
    );
    assert!(
        output.stdout.is_empty(),
        "a failed clean suite must not print mutant results"
    );
    let stderr = String::from_utf8(output.stderr).expect("mutation error output must be UTF-8");
    assert!(
        stderr.contains("clean cargo test failed") && stderr.contains("is_unrelated_and_failing"),
        "the clean-suite failure must be clear: {stderr}"
    );
}

#[test]
fn installed_command_checks_each_selected_package_before_mutation() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let checked = fixture.join("checked").join("src").join("lib.rs");
    let other = fixture.join("other").join("src").join("lib.rs");
    fs::write(&other, "pub fn value() -> bool { true }\n")
        .expect("mutable source for the failing package must be written");

    let output = Command::new(command_path(&install))
        .args([&checked, &other])
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start");

    assert!(
        !output.status.success(),
        "a selected package with a failed clean suite must stop the run"
    );
    assert!(
        output.stdout.is_empty(),
        "no mutant result can precede all clean package checks"
    );
    let stderr = String::from_utf8(output.stderr).expect("mutation error output must be UTF-8");
    assert!(
        stderr.contains("clean cargo test failed") && stderr.contains("is_unrelated_and_failing"),
        "the second package failure must be clear: {stderr}"
    );
}

#[test]
fn installed_command_skips_mutants_that_do_not_compile() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    fs::write(
        &source,
        "pub fn first() -> String { \"a\".to_owned() + \"b\" }\npub fn second() -> String { \"c\".to_owned() + \"d\" }\n",
    )
    .expect("compile rejection source must be written");
    fs::write(
        fixture.join("checked").join("tests").join("mutation.rs"),
        "use mutation_checked::{first, second};\n\n#[test]\nfn strings_join() {\n    assert_eq!(first(), \"ab\");\n    assert_eq!(second(), \"cd\");\n}\n",
    )
    .expect("compile rejection test must be written");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "mutation run must complete: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("mutation output must be UTF-8");
    assert!(
        stdout.contains("Killed: 0")
            && stdout.contains("Escaped: 0")
            && stdout.contains("Errored: 0")
            && stdout.contains("Skipped: 2"),
        "compiler-rejected mutants must be skipped: {stdout}"
    );
    assert!(
        stdout.matches("mutant did not compile").count() == 2,
        "each skipped result must explain the compile rejection: {stdout}"
    );
}

/// Default Cargo path starts one child process per mutant attempt.
#[cfg(unix)]
#[test]
fn installed_command_runs_one_cargo_command_per_mutant() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    add_per_mutant_cargo_gate(&source);
    let fake_cargo = root.join("one-cargo-per-mutant");
    let record = root.join("one-cargo-per-mutant-record");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\nprintf '%s\n' \"$*\" >> \"$MUTARUST_CARGO_RECORD\"\nexec \"$MUTARUST_REAL_CARGO\" \"$@\"\n",
    )
    .expect("recording Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("recording Cargo command must be executable");

    let output = Command::new(command_path(&install))
        .args(["--workers", "1"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_CARGO_RECORD", &record)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "one-cargo run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("output must be UTF-8");
    assert!(
        stdout.contains("Killed: 1") && stdout.contains("Escaped: 1"),
        "mutant states must stay classified: {stdout}"
    );
    let records = fs::read_to_string(&record).expect("cargo record must be readable");
    let mutant_commands = records
        .lines()
        .filter(|line| line.contains("test") && !line.contains("--no-run"))
        .count();
    let compile_only = records
        .lines()
        .filter(|line| line.contains("--no-run"))
        .count();
    assert_eq!(
        compile_only, 0,
        "default Cargo path must not run a separate compile command: {records}"
    );
    assert_eq!(
        mutant_commands, 3,
        "clean suite plus two mutants must each run one cargo test: {records}"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_compiles_eligible_mutants_once_with_schemata() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("source must be readable");
    let temporary_root = root.join("schemata-temporary");
    let fake_cargo = root.join("schemata-cargo");
    let record = root.join("schemata-cargo-record");
    fs::create_dir(&temporary_root).expect("temporary root must be created");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\nprintf '%s\n' \"$*\" >> \"$MUTARUST_CARGO_RECORD\"\nexec \"$MUTARUST_REAL_CARGO\" \"$@\"\n",
    )
    .expect("recording Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("recording Cargo command must be executable");

    let output = Command::new(command_path(&install))
        .args(["--workers", "2"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_CARGO_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "schemata run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("output must be UTF-8");
    assert!(
        stdout.contains("Killed: 1") && stdout.contains("Escaped: 1"),
        "schemata must classify mutants accurately: {stdout}"
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert!(
        mutarust_temp_entries(&temporary_root).is_empty(),
        "schemata run must remove temporary workspaces"
    );
    let records = fs::read_to_string(&record).expect("cargo record must be readable");
    assert_eq!(
        records.lines().count(),
        1,
        "schemata must compile eligible mutants in one Cargo invocation: {records}"
    );
}

fn add_per_mutant_cargo_gate(source: &Path) {
    let original = fs::read_to_string(source).expect("fixture source must be readable");
    fs::write(source, format!("#![deny(unused_variables)]\n{original}"))
        .expect("fixture source must accept deny attribute");
}

/// Locks the three Cargo mutant states for later single-invocation classification.
///
/// A mutant that does not build is skipped. A mutant that builds and fails a test
/// is killed. A mutant that builds and passes all tests is escaped.
#[test]
fn installed_command_locks_skipped_killed_and_escaped_mutant_states() {
    let root = smoke_root();
    let install = install_command(&root);

    let skipped = run_state_lock_package(
        &root,
        &install,
        "state-skipped",
        "pub fn joined() -> String { \"a\".to_owned() + \"b\" }\n",
        "use state_skipped::joined;\n\n#[test]\nfn joins() {\n    assert_eq!(joined(), \"ab\");\n}\n",
    );
    assert!(
        skipped.contains("Skipped: 1")
            && skipped.contains("Killed: 0")
            && skipped.contains("Escaped: 0")
            && skipped.contains("Errored: 0")
            && skipped.contains("mutant did not compile"),
        "a mutant that does not build must be skipped: {skipped}"
    );

    let killed = run_state_lock_package(
        &root,
        &install,
        "state-killed",
        "pub fn checked() -> bool { let value = true; value }\n",
        "use state_killed::checked;\n\n#[test]\nfn detects() {\n    assert!(checked());\n}\n",
    );
    assert!(
        killed.contains("Killed: 1")
            && killed.contains("Escaped: 0")
            && killed.contains("Skipped: 0")
            && killed.contains("Errored: 0"),
        "a mutant that builds and fails a test must be killed: {killed}"
    );

    let escaped = run_state_lock_package(
        &root,
        &install,
        "state-escaped",
        "pub fn unchecked() -> bool { let value = true; value }\n",
        "use state_escaped::unchecked;\n\n#[test]\nfn ignores_return() {\n    let _ = unchecked();\n}\n",
    );
    assert!(
        escaped.contains("Escaped: 1")
            && escaped.contains("Killed: 0")
            && escaped.contains("Skipped: 0")
            && escaped.contains("Errored: 0"),
        "a mutant that builds and passes all tests must be escaped: {escaped}"
    );
}

/// Locks the classification for a mutant whose test binary dies at run time.
///
/// The mutating `arithmetic/base` mutants make the test binary recurse until
/// it aborts with a stack overflow. That is a killed mutant, not a skipped
/// compile failure: Cargo built the mutant, ran its test binary, and the run
/// failed. The run also holds mutants that really do not build, such as
/// removed `else` branches, and those stay skipped.
#[test]
fn installed_command_kills_a_mutant_whose_test_binary_crashes() {
    let root = smoke_root();
    let install = install_command(&root);
    let crashed = run_state_lock_package(
        &root,
        &install,
        "state-crash",
        "pub fn count(n: u32) -> u32 { if n == 0 { 0 } else { count(n - 1) + 1 } }\n",
        "use state_crash::count;\n\n#[test]\nfn counts() {\n    assert_eq!(count(3), 3);\n}\n",
    );
    assert_eq!(
        crashed.matches("killed src/lib.rs arithmetic/base").count(),
        2,
        "the crashing mutants must be killed: {crashed}"
    );
    assert!(
        !crashed.contains("skipped src/lib.rs arithmetic/base"),
        "a crashed test binary must not be reported as a compile failure: {crashed}"
    );
}

fn run_state_lock_package(
    root: &Path,
    install: &Path,
    name: &str,
    library: &str,
    test_source: &str,
) -> String {
    let package = root.join(name);
    fs::create_dir_all(package.join("src")).expect("state lock package source must be created");
    fs::create_dir_all(package.join("tests")).expect("state lock package tests must be created");
    fs::write(
        package.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    )
    .expect("state lock package manifest must be written");
    let source = package.join("src").join("lib.rs");
    fs::write(&source, library).expect("state lock library must be written");
    fs::write(package.join("tests").join("detect.rs"), test_source)
        .expect("state lock test must be written");
    let source_before = fs::read(&source).expect("state lock source must be readable");

    let output = Command::new(command_path(install))
        .args(["--workers", "1"])
        .arg(&source)
        .current_dir(&package)
        .output()
        .expect("installed mutarust must start the state lock run");

    assert!(
        output.status.success(),
        "{name} state lock run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read(&source).expect("state lock source must remain readable"),
        source_before,
        "{name} state lock run must not change user source"
    );
    String::from_utf8(output.stdout).expect("state lock output must be UTF-8")
}

#[cfg(unix)]
#[test]
fn installed_command_reports_a_failed_test_command_as_errored() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    fs::write(
        &source,
        "pub fn checked() -> bool { let value = true; value }\n",
    )
    .expect("single-mutant source must be written");
    let fake_cargo = root.join("vanishing-cargo");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\nif ! grep -q false checked/src/lib.rs 2>/dev/null; then\n  \"$MUTARUST_REAL_CARGO\" \"$@\"\n  status=$?\n  rm \"$0\"\n  exit $status\nfi\nexit 1\n",
    )
    .expect("temporary Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("temporary Cargo command must be executable");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .output()
        .expect("installed mutarust must start");

    assert!(output.status.success(), "mutation run must complete");
    let stdout = String::from_utf8(output.stdout).expect("mutation output must be UTF-8");
    assert!(
        stdout.contains("Killed: 0")
            && stdout.contains("Escaped: 0")
            && stdout.contains("Errored: 1")
            && stdout.contains("Skipped: 0")
            && stdout.contains("could not run cargo test"),
        "a command-start failure must be errored: {stdout}"
    );
}

#[test]
fn installed_command_preserves_existing_user_changes() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let tracked_test = fixture.join("checked").join("tests").join("mutation.rs");
    let untracked = fixture.join("local-notes.txt");
    run_git(&fixture, &["init"]);
    run_git(
        &fixture,
        &["config", "user.email", "mutarust@example.invalid"],
    );
    run_git(&fixture, &["config", "user.name", "Mutarust Test"]);
    run_git(&fixture, &["add", "."]);
    run_git(&fixture, &["commit", "-m", "fixture"]);
    fs::write(
        &source,
        "pub fn checked() -> bool { let value = true; value }\npub fn unchecked() -> bool { let value = true; value }\n// tracked local source change\n",
    )
    .expect("tracked source change must be written");
    fs::write(
        &tracked_test,
        "#[test]\nfn detects_checked_value() {\n    assert!(mutation_checked::checked());\n}\n// tracked local test change\n",
    )
    .expect("tracked test change must be written");
    fs::write(&untracked, "untracked user data\n").expect("untracked file must be written");
    let status_before = git_status(&fixture);
    let source_before = fs::read(&source).expect("changed source must be readable");
    let test_before = fs::read(&tracked_test).expect("changed test must be readable");
    let untracked_before = fs::read(&untracked).expect("untracked file must be readable");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "mutation run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        git_status(&fixture),
        status_before,
        "Git status must not change"
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert_eq!(fs::read(&tracked_test).unwrap(), test_before);
    assert_eq!(fs::read(&untracked).unwrap(), untracked_before);
}

#[test]
fn installed_command_runs_external_source_with_local_dependency_and_configuration() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_external_mutation_fixture(&root);
    let source = fixture.join("external").join("lib.rs");
    let project = fixture.join("project");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&project)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "external source mutation run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("mutation output must be UTF-8");
    assert!(
        stdout.contains("Killed:") && stdout.contains("Escaped: 1"),
        "the external source must use its package tests: {stdout}"
    );
    assert!(
        !project.join("Cargo.lock").exists(),
        "source discovery must not create a user Cargo lock file"
    );
    assert_eq!(
        fs::read_to_string(source).expect("external source must remain readable"),
        "pub fn checked() -> bool { let value = true; value }\npub fn unchecked() -> bool { let value = true; value }\npub fn configured() -> bool { cfg!(config_check) }\npub fn local_value() -> u8 { local_support::value() }\n",
        "the mutation run must not change the external user source"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_copies_workspace_symbolic_links() {
    use std::os::unix::fs::symlink;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    fs::write(fixture.join("AGENTS.md"), "agents\n").expect("agents guide must be written");
    symlink("AGENTS.md", fixture.join("CLAUDE.md"))
        .expect("workspace symbolic link must be created");

    let output = Command::new(command_path(&install))
        .args(["--enable", "conditional/bool-literal"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "a workspace with a symbolic link must mutate: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("mutation output must be UTF-8");
    assert!(
        stdout.contains("Killed:") && stdout.contains("Total:"),
        "symbolic-link workspaces must complete mutation results: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_review_ignores_unrelated_cargo_configuration_data() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let configuration = fixture.join(".cargo");
    let unrelated = configuration.join("unrelated-cache");
    fs::create_dir_all(&configuration).expect("Cargo configuration directory must be created");
    fs::write(configuration.join("config.toml"), "[build]\n")
        .expect("Cargo configuration must be written");
    fs::write(&unrelated, vec![0_u8; 1024 * 1024]).expect("unrelated Cargo data must be written");
    let fake_cargo = root.join("cargo-copy-check");
    fs::write(
        &fake_cargo,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec '{}' \"$@\"\nfi\nif [ -e .cargo/unrelated-cache ]; then\n  echo 'unrelated Cargo data was copied' >&2\n  exit 91\nfi\nexec '{}' \"$@\"\n",
            env!("CARGO"),
            env!("CARGO")
        ),
    )
    .expect("Cargo copy check must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("Cargo copy check must be executable");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "unrelated Cargo data must not enter mutation workspaces: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn installed_command_review_copies_recursive_cargo_configuration_includes() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let configuration = fixture.join(".cargo");
    fs::create_dir_all(configuration.join("nested"))
        .expect("nested Cargo configuration directory must be created");
    fs::write(
        configuration.join("config.toml"),
        "include = [\"shared.toml\"]\n",
    )
    .expect("Cargo configuration must be written");
    fs::write(
        configuration.join("shared.toml"),
        "include = [\"nested/settings.toml\"]\n",
    )
    .expect("included Cargo configuration must be written");
    fs::write(
        configuration.join("nested").join("settings.toml"),
        "[build]\n",
    )
    .expect("recursive Cargo configuration must be written");
    let fake_cargo = root.join("cargo-include-check");
    fs::write(
        &fake_cargo,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec '{}' \"$@\"\nfi\nif [ ! -f .cargo/shared.toml ] || [ ! -f .cargo/nested/settings.toml ]; then\n  echo 'Cargo configuration include was not copied' >&2\n  exit 92\nfi\nexec '{}' \"$@\"\n",
            env!("CARGO"),
            env!("CARGO")
        ),
    )
    .expect("Cargo include check must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("Cargo include check must be executable");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "recursive Cargo configuration includes must enter the isolated workspace: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn installed_command_review_uses_only_the_active_cargo_configuration() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let configuration = fixture.join(".cargo");
    fs::create_dir_all(&configuration).expect("Cargo configuration directory must be created");
    fs::write(configuration.join("config"), "[build]\n")
        .expect("active Cargo configuration must be written");
    fs::write(configuration.join("config.toml"), "not valid TOML = [")
        .expect("inactive Cargo configuration must be written");
    let fake_cargo = root.join("cargo-active-configuration-check");
    fs::write(
        &fake_cargo,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec '{}' \"$@\"\nfi\nexit 0\n",
            env!("CARGO")
        ),
    )
    .expect("Cargo configuration check must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("Cargo configuration check must be executable");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "an inactive Cargo configuration must not stop mutation testing: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn installed_command_review_isolates_cargo_home_configuration() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let metadata = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(&fixture)
        .output()
        .expect("Cargo metadata must start");
    assert!(metadata.status.success(), "Cargo metadata must succeed");
    let metadata_path = root.join("cargo-home-metadata.json");
    fs::write(&metadata_path, metadata.stdout).expect("Cargo metadata must be recorded");
    let cargo_home = root.join("cargo-home");
    let included = root.join("cargo-home-shared.toml");
    let missing = root.join("missing-cargo-home-include.toml");
    let runner = root.join("cargo-home-runner");
    fs::create_dir_all(&cargo_home).expect("Cargo home must be created");
    fs::write(&included, "[build]\n").expect("included Cargo configuration must be written");
    fs::write(cargo_home.join("cache-sentinel"), b"cache")
        .expect("Cargo home cache sentinel must be written");
    fs::write(&runner, "runner").expect("Cargo home runner must be written");
    fs::write(
        cargo_home.join("config.toml"),
        format!(
            "include = [\"{}\", {{ path = \"{}\", optional = true }}]\n[target.'cfg(unix)']\nrunner = \"cargo-home-runner --flag\"\n",
            included.display(),
            missing.display()
        ),
    )
    .expect("Cargo home configuration must be written");
    let fake_cargo = root.join("cargo-home-isolation-check");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  cat \"$MUTARUST_METADATA\"\n  exit 0\nfi\nif [ \"$CARGO_HOME\" = \"$MUTARUST_ORIGINAL_CARGO_HOME\" ]; then\n  echo 'Cargo used the original Cargo home' >&2\n  exit 93\nfi\nif grep -F -q \"$MUTARUST_ORIGINAL_INCLUDE\" \"$CARGO_HOME/config.toml\"; then\n  echo 'Cargo configuration kept an absolute source include' >&2\n  exit 94\nfi\nif grep -F -q \"$MUTARUST_MISSING_INCLUDE\" \"$CARGO_HOME/config.toml\"; then\n  echo 'Cargo configuration kept an external optional include' >&2\n  exit 95\nfi\ncopied_include=$(sed -n 's/.*\"\\([^\"]*cargo-home-shared.toml\\)\".*/\\1/p' \"$CARGO_HOME/config.toml\")\nif [ ! -f \"$copied_include\" ]; then\n  echo 'copied Cargo configuration include does not exist' >&2\n  exit 96\nfi\nif [ -e \"$CARGO_HOME/cache-sentinel\" ]; then\n  echo 'unrelated Cargo home data entered the isolated workspace' >&2\n  exit 97\nfi\nif [ ! -f \"$CARGO_HOME/../cargo-home-runner\" ]; then\n  echo 'relative Cargo runner was not copied' >&2\n  exit 98\nfi\nexit 0\n",
    )
    .expect("Cargo home isolation check must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("Cargo home isolation check must be executable");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("CARGO_HOME", &cargo_home)
        .env("MUTARUST_ORIGINAL_CARGO_HOME", &cargo_home)
        .env("MUTARUST_ORIGINAL_INCLUDE", &included)
        .env("MUTARUST_MISSING_INCLUDE", &missing)
        .env("MUTARUST_METADATA", &metadata_path)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "Cargo home configuration must be isolated: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn installed_command_review_shares_the_cargo_home_registry_cache_and_credentials() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let metadata = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(&fixture)
        .output()
        .expect("Cargo metadata must start");
    assert!(metadata.status.success(), "Cargo metadata must succeed");
    let metadata_path = root.join("cargo-cache-metadata.json");
    fs::write(&metadata_path, metadata.stdout).expect("Cargo metadata must be recorded");
    let cargo_home = root.join("cargo-cache-home");
    fs::create_dir_all(cargo_home.join("registry").join("cache"))
        .expect("registry cache directory must be created");
    fs::create_dir_all(cargo_home.join("git").join("db"))
        .expect("git cache directory must be created");
    fs::write(
        cargo_home
            .join("registry")
            .join("cache")
            .join("warm-sentinel"),
        b"cache",
    )
    .expect("warm registry sentinel must be written");
    fs::write(
        cargo_home.join("git").join("db").join("warm-sentinel"),
        b"git",
    )
    .expect("warm git sentinel must be written");
    fs::write(cargo_home.join("credentials.toml"), b"token = \"warm\"")
        .expect("Cargo home credentials must be written");
    fs::write(cargo_home.join("cache-sentinel"), b"cache")
        .expect("Cargo home cache sentinel must be written");
    fs::write(cargo_home.join("config.toml"), "[net]\n")
        .expect("Cargo home configuration must be written");
    let fake_cargo = root.join("cargo-cache-share-check");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  cat \"$MUTARUST_METADATA\"\n  exit 0\nfi\nif [ \"$CARGO_HOME\" = \"$MUTARUST_ORIGINAL_CARGO_HOME\" ]; then\n  echo 'Cargo used the original Cargo home' >&2\n  exit 93\nfi\nif [ ! -e \"$CARGO_HOME/registry/cache/warm-sentinel\" ]; then\n  echo 'the registry cache did not follow the isolated Cargo home' >&2\n  exit 99\nfi\nif [ ! -e \"$CARGO_HOME/git/db/warm-sentinel\" ]; then\n  echo 'the git checkout cache did not follow the isolated Cargo home' >&2\n  exit 98\nfi\nif ! grep -F -q 'token = \"warm\"' \"$CARGO_HOME/credentials.toml\"; then\n  echo 'Cargo credentials did not follow the isolated Cargo home' >&2\n  exit 96\nfi\nif [ -e \"$CARGO_HOME/cache-sentinel\" ]; then\n  echo 'unrelated Cargo home data entered the isolated workspace' >&2\n  exit 97\nfi\nexit 0\n",
    )
    .expect("Cargo cache share check must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("Cargo cache share check must be executable");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("CARGO_HOME", &cargo_home)
        .env("MUTARUST_ORIGINAL_CARGO_HOME", &cargo_home)
        .env("MUTARUST_METADATA", &metadata_path)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "the registry cache and credentials must follow the isolated Cargo home: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn installed_command_review_isolates_cargo_configuration_patch_paths() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let patch = root.join("patch-support");
    fs::create_dir_all(patch.join("src")).expect("patch source directory must be created");
    fs::write(
        patch.join("Cargo.toml"),
        "[package]\nname = \"patch-support\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("patch manifest must be written");
    fs::write(
        patch.join("src").join("lib.rs"),
        "pub fn value() -> u8 { 1 }\n",
    )
    .expect("patch source must be written");
    let configuration = fixture.join(".cargo");
    fs::create_dir_all(&configuration).expect("Cargo configuration directory must be created");
    fs::write(
        configuration.join("config.toml"),
        "[patch.crates-io]\npatch-support = { path = \"../../patch-support\" }\n",
    )
    .expect("Cargo patch configuration must be written");
    let fake_cargo = root.join("cargo-patch-isolation-check");
    fs::write(
        &fake_cargo,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec '{}' \"$@\"\nfi\npatch_value=$(sed -n 's/.*path = \"\\([^\"]*\\)\".*/\\1/p' .cargo/config.toml)\ncopied_patch=$(cd .cargo/\"$patch_value\" && pwd)\nif [ \"$copied_patch\" = \"$MUTARUST_ORIGINAL_PATCH\" ]; then\n  echo 'Cargo patch kept its original path' >&2\n  exit 91\nfi\nif [ ! -f \"$copied_patch/src/lib.rs\" ]; then\n  echo 'Cargo patch source was not copied' >&2\n  exit 92\nfi\necho isolated > \"$copied_patch/marker\"\nexit 0\n",
            env!("CARGO")
        ),
    )
    .expect("Cargo patch isolation check must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("Cargo patch isolation check must be executable");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_ORIGINAL_PATCH", &patch)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "Cargo patch path must be isolated: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !patch.join("marker").exists(),
        "the original Cargo patch must stay unchanged"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_review_copies_a_source_directory_named_target() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let package = fixture.join("checked");
    let target_module = package.join("src").join("target");
    fs::create_dir_all(&target_module).expect("target module directory must be created");
    fs::create_dir_all(package.join(".cargo"))
        .expect("nested Cargo data directory must be created");
    fs::write(package.join(".cargo").join("cache"), b"cache")
        .expect("nested Cargo data must be written");
    fs::write(package.join(".git"), "gitdir: user-worktree\n")
        .expect("nested Git metadata must be written");
    fs::write(
        package.join("src").join("lib.rs"),
        "mod target;\npub use target::checked;\n",
    )
    .expect("target module root must be written");
    let source = target_module.join("mod.rs");
    fs::write(
        &source,
        "pub fn checked() -> bool { let value = true; value }\n",
    )
    .expect("target module source must be written");
    let fake_cargo = root.join("cargo-target-module-check");
    fs::write(
        &fake_cargo,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec '{}' \"$@\"\nfi\nif [ ! -f checked/src/target/mod.rs ]; then\n  echo 'source target module was not copied' >&2\n  exit 96\nfi\nif [ -e checked/.cargo ] || [ -e checked/.git ]; then\n  echo 'nested Cargo or Git metadata was copied' >&2\n  exit 99\nfi\nexit 0\n",
            env!("CARGO")
        ),
    )
    .expect("target module check must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("target module check must be executable");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "a source directory named target must be copied: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Escaped: 1") && stdout.contains("Errored: 0"),
        "the target module mutant must run: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_review_excludes_local_dependency_build_data() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_external_mutation_fixture(&root);
    let source = fixture.join("external").join("lib.rs");
    let project = fixture.join("project");
    let dependency_target = fixture.join("support").join("target");
    fs::create_dir_all(&dependency_target)
        .expect("local dependency target directory must be created");
    fs::write(
        dependency_target.join("large-artifact"),
        vec![0_u8; 1024 * 1024],
    )
    .expect("local dependency build data must be written");
    let fake_cargo = root.join("cargo-dependency-target-check");
    fs::write(
        &fake_cargo,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec '{}' \"$@\"\nfi\nif [ -e ../support/target ]; then\n  echo 'local dependency build data was copied' >&2\n  exit 100\nfi\nexit 0\n",
            env!("CARGO")
        ),
    )
    .expect("local dependency target check must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("local dependency target check must be executable");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&project)
        .env("CARGO", &fake_cargo)
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "local dependency build data must not be copied: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn installed_command_review_ignores_unrelated_manifests() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let unrelated = fixture.join("checked").join("fixtures");
    fs::create_dir_all(&unrelated).expect("unrelated fixture directory must be created");
    fs::write(
        unrelated.join("Cargo.toml"),
        "this is not a Cargo manifest\n",
    )
    .expect("unrelated manifest data must be written");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "an unrelated manifest must not stop mutation testing: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn installed_command_rewrites_an_absolute_cargo_target_path() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_external_mutation_fixture(&root);
    let source = fixture.join("external").join("lib.rs");
    let project = fixture.join("project");
    let manifest = project.join("application").join("Cargo.toml");
    let text = fs::read_to_string(&manifest).expect("application manifest must be readable");
    fs::write(
        &manifest,
        text.replace(
            "path = \"../../external/lib.rs\"",
            &format!("path = \"{}\"", source.display()),
        ),
    )
    .expect("absolute target manifest must be written");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&project)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "absolute Cargo target mutation run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Killed: 1") && stdout.contains("Escaped: 1"),
        "Cargo must test the copied absolute target: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_rewrites_an_absolute_cargo_runner_path() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let runner = root.join("outside-runner");
    fs::write(
        &runner,
        "#!/bin/sh\nif [ \"$0\" = \"$MUTARUST_SOURCE_RUNNER\" ]; then\n  exit 75\nfi\nexec \"$@\"\n",
    )
    .expect("Cargo runner must be written");
    fs::set_permissions(&runner, fs::Permissions::from_mode(0o755))
        .expect("Cargo runner must be executable");
    fs::create_dir_all(fixture.join(".cargo"))
        .expect("Cargo configuration directory must be created");
    fs::write(
        fixture.join(".cargo").join("config.toml"),
        format!("[target.'cfg(unix)']\nrunner = \"{}\"\n", runner.display()),
    )
    .expect("Cargo configuration must be written");
    let source = fixture.join("checked").join("src").join("lib.rs");

    let output = Command::new(command_path(&install))
        .arg(&source)
        .current_dir(&fixture)
        .env("MUTARUST_SOURCE_RUNNER", &runner)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "the copied Cargo configuration must use the copied runner: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Killed: 1")
            && stdout.contains("Escaped: 1")
            && stdout.contains("Errored: 0"),
        "the copied runner must run the mutation tests: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_tests_one_mutation_per_temporary_workspace() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    add_per_mutant_cargo_gate(&source);
    let fake_cargo = root.join("recording-cargo");
    let record = root.join("mutant-tests");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\ncase \" $* \" in\n  *\" --no-run \"*) exec \"$MUTARUST_REAL_CARGO\" \"$@\" ;;\nesac\nif grep -q false checked/src/lib.rs 2>/dev/null; then\n  checked=true\n  unchecked=true\n  grep -q 'pub fn checked() -> bool { let value = false; value }' checked/src/lib.rs && checked=false\n  grep -q 'pub fn unchecked() -> bool { let value = false; value }' checked/src/lib.rs && unchecked=false\n  mode=$(stat -c %a \"$PWD\" 2>/dev/null || stat -f %Lp \"$PWD\")\n  side_effect=clean\n  if [ -f mutant-side-effect.txt ] || [ -f checked/mutant-side-effect.txt ]; then\n    side_effect=dirty\n  fi\n  printf 'side-effect\\n' > mutant-side-effect.txt\n  printf 'side-effect\\n' > checked/mutant-side-effect.txt\n  printf '%s|%s|%s|%s|%s\\n' \"$PWD\" \"$checked\" \"$unchecked\" \"$mode\" \"$side_effect\" >> \"$MUTARUST_TEST_RECORD\"\nfi\nexec \"$MUTARUST_REAL_CARGO\" \"$@\"\n",
    )
    .expect("recording Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("recording Cargo command must be executable");

    let output = Command::new(command_path(&install))
        .args(["--workers", "1"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_TEST_RECORD", &record)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "recorded mutation run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records = fs::read_to_string(record).expect("mutant test record must be readable");
    let records = records
        .lines()
        .map(|line| line.split('|').collect::<Vec<_>>())
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 2, "exactly two mutant tests must run");
    assert_eq!(
        records[0][0], records[1][0],
        "one worker must reuse its workspace path across mutants"
    );
    let mutations = records
        .iter()
        .map(|record| (record[1], record[2]))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        mutations,
        [("false", "true"), ("true", "false")].into(),
        "each test workspace must contain exactly one mutation"
    );
    for record in records {
        assert_eq!(record[3], "700", "temporary workspaces must be private");
        assert_eq!(
            record[4], "clean",
            "files outside target must reset between consecutive mutants"
        );
        assert!(
            !Path::new(record[0]).exists(),
            "each temporary workspace must be removed"
        );
    }
}

#[cfg(unix)]
#[test]
fn installed_command_dry_run_does_not_write_or_test() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("source must be readable");
    let temporary_root = root.join("dry-run-temporary");
    let fake_cargo = root.join("dry-run-cargo");
    fs::create_dir(&temporary_root).expect("temporary root must be created");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\nprintf 'cargo test ran\\n' > \"$MUTARUST_CARGO_RECORD\"\nexit 1\n",
    )
    .expect("dry-run Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("dry-run Cargo command must be executable");
    let record = root.join("dry-run-cargo-record");

    let output = Command::new(command_path(&install))
        .args(["--dry-run"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_CARGO_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must start dry run");

    assert!(
        output.status.success(),
        "dry run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("dry-run output must be UTF-8"),
        "Total: 2 mutation(s) would be generated. No files written, no tests run.\n"
    );
    assert!(!record.exists(), "dry run must not start Cargo tests");
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert!(
        mutarust_temp_entries(&temporary_root).is_empty(),
        "dry run must not create mutation workspaces"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_no_exec_keeps_generated_mutants() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("source must be readable");
    let temporary_root = root.join("no-exec-temporary");
    let fake_cargo = root.join("no-exec-cargo");
    fs::create_dir(&temporary_root).expect("temporary root must be created");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\nprintf 'cargo test ran\\n' > \"$MUTARUST_CARGO_RECORD\"\nexit 1\n",
    )
    .expect("no-exec Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("no-exec Cargo command must be executable");
    let record = root.join("no-exec-cargo-record");

    let output = Command::new(command_path(&install))
        .args(["--no-exec"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_CARGO_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must start no-exec run");

    assert!(
        output.status.success(),
        "no-exec run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("no-exec output must be UTF-8");
    assert!(
        stdout.contains("Generated: 2") && stdout.contains("mutation area:"),
        "no-exec output must report generated areas: {stdout}"
    );
    assert!(!record.exists(), "no-exec must not start Cargo tests");
    assert_eq!(fs::read(&source).unwrap(), source_before);
    let entries = mutarust_temp_entries(&temporary_root);
    assert_eq!(
        entries.len(),
        2,
        "no-exec must keep each mutation workspace"
    );
    assert!(
        entries
            .iter()
            .all(|path| path.join("checked/src/lib.rs").is_file()),
        "each generated mutation area must contain the selected source"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_reuses_clean_suite_target_for_first_mutant() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    add_per_mutant_cargo_gate(&source);
    let source_before = fs::read(&source).expect("source must be readable");
    let temporary_root = root.join("clean-reuse-temporary");
    let fake_cargo = root.join("clean-reuse-cargo");
    let record = root.join("clean-reuse-record");
    fs::create_dir(&temporary_root).expect("temporary root must be created");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\ntarget=\nprevious=\nfor argument in \"$@\"; do\n  if [ \"$previous\" = \"--target-dir\" ]; then\n    target=$argument\n  fi\n  previous=$argument\ndone\nmutated=no\nif grep -q false checked/src/lib.rs 2>/dev/null; then\n  mutated=yes\nfi\nprintf '%s|%s\\n' \"$mutated\" \"$target\" >> \"$MUTARUST_TARGET_RECORD\"\nexec \"$MUTARUST_REAL_CARGO\" \"$@\"\n",
    )
    .expect("recording Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("recording Cargo command must be executable");

    let output = Command::new(command_path(&install))
        .args(["--workers", "1"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_TARGET_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "clean-suite reuse run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert!(
        mutarust_temp_entries(&temporary_root).is_empty(),
        "normal run must remove temporary clean and mutation workspaces"
    );

    let records = fs::read_to_string(&record).expect("target record must be readable");
    let records = records
        .lines()
        .filter_map(|line| {
            let (mutated, target) = line.split_once('|')?;
            Some((mutated.to_owned(), target.to_owned()))
        })
        .collect::<Vec<_>>();
    let clean_target = records
        .iter()
        .find(|(mutated, _)| mutated == "no")
        .map(|(_, target)| target.as_str())
        .expect("clean suite must run cargo test");
    let first_mutant_target = records
        .iter()
        .find(|(mutated, _)| mutated == "yes")
        .map(|(_, target)| target.as_str())
        .expect("first mutant must run cargo");
    assert_eq!(
        first_mutant_target, clean_target,
        "first mutation worker must reuse the clean suite target directory; records: {records:?}"
    );
}

/// Each parallel mutation worker gets its own warm clean-suite build copy.
///
/// Workers never share a writable target directory. Each first mutant compile
/// for a worker sees an already-populated target tree from the clean suite.
#[cfg(unix)]
#[test]
fn installed_command_seeds_each_parallel_worker_from_clean_suite() {
    use std::collections::BTreeSet;
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    add_per_mutant_cargo_gate(&source);
    let source_before = fs::read(&source).expect("source must be readable");
    let temporary_root = root.join("parallel-seed-temporary");
    let fake_cargo = root.join("parallel-seed-cargo");
    let record = root.join("parallel-seed-record");
    fs::create_dir(&temporary_root).expect("temporary root must be created");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\ntarget=\nprevious=\nfor argument in \"$@\"; do\n  if [ \"$previous\" = \"--target-dir\" ]; then\n    target=$argument\n  fi\n  previous=$argument\ndone\nmutated=no\nif grep -q false checked/src/lib.rs 2>/dev/null; then\n  mutated=yes\nfi\nwarm=no\nif [ -n \"$target\" ] && [ -d \"$target\" ] && [ -n \"$(ls -A \"$target\" 2>/dev/null)\" ]; then\n  warm=yes\nfi\nprintf '%s|%s|%s\n' \"$mutated\" \"$warm\" \"$target\" >> \"$MUTARUST_TARGET_RECORD\"\nexec \"$MUTARUST_REAL_CARGO\" \"$@\"\n",
    )
    .expect("recording Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("recording Cargo command must be executable");

    let sequential = Command::new(command_path(&install))
        .args(["--workers", "1"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("sequential baseline must start");
    let parallel = Command::new(command_path(&install))
        .args(["--workers", "2"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_TARGET_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("parallel seed run must start");

    assert!(
        sequential.status.success(),
        "sequential baseline must succeed: {}",
        String::from_utf8_lossy(&sequential.stderr)
    );
    assert!(
        parallel.status.success(),
        "parallel seed run must succeed: {}",
        String::from_utf8_lossy(&parallel.stderr)
    );
    let sequential_stdout =
        String::from_utf8(sequential.stdout).expect("sequential output must be UTF-8");
    let parallel_stdout =
        String::from_utf8(parallel.stdout).expect("parallel output must be UTF-8");
    assert_eq!(
        parallel_stdout, sequential_stdout,
        "parallel workers must keep the same mutant results as one worker"
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert!(
        mutarust_temp_entries(&temporary_root).is_empty(),
        "normal parallel run must remove temporary build copies"
    );

    let records = fs::read_to_string(&record).expect("target record must be readable");
    let mutant_targets = records
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '|');
            let mutated = parts.next()?;
            let warm = parts.next()?;
            let target = parts.next()?;
            (mutated == "yes").then(|| (warm.to_owned(), target.to_owned()))
        })
        .collect::<Vec<_>>();
    let first_targets_by_dir = {
        let mut seen = BTreeSet::new();
        let mut firsts = Vec::new();
        for (warm, target) in &mutant_targets {
            if seen.insert(target.clone()) {
                firsts.push((warm.clone(), target.clone()));
            }
        }
        firsts
    };
    assert!(
        first_targets_by_dir.len() >= 2,
        "two workers must use distinct target directories; records: {records}"
    );
    assert!(
        first_targets_by_dir.iter().all(|(warm, _)| warm == "yes"),
        "each worker's first mutant compile must see a warm clean-suite target; records: {records}"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_keeps_requested_mutation_workspaces() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("source must be readable");
    let temporary_root = root.join("keep-temporary-root");
    fs::create_dir(&temporary_root).expect("temporary root must be created");

    let output = Command::new(command_path(&install))
        .args(["--do-not-remove-tmp-folder"])
        .arg(&source)
        .current_dir(&fixture)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must start retained run");

    assert!(
        output.status.success(),
        "retained run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("mutation area:"),
        "retained run must report mutation areas"
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert_eq!(
        mutarust_temp_entries(&temporary_root).len(),
        2,
        "retained run must keep only mutation workspaces"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_reports_retained_area_after_a_test_command_error() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let temporary_root = root.join("retained-error-temporary");
    let fake_cargo = root.join("retained-error-cargo");
    fs::create_dir(&temporary_root).expect("temporary root must be created");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\nif ! grep -q false checked/src/lib.rs 2>/dev/null; then\n  chmod 000 \"$0\"\n  exit 0\nfi\nexit 0\n",
    )
    .expect("retained-error Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("retained-error Cargo command must be executable");

    let output = Command::new(command_path(&install))
        .args(["--do-not-remove-tmp-folder"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must start retained error run");

    assert!(
        output.status.success(),
        "retained error run must complete: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("retained output must be UTF-8");
    assert!(
        (stdout.contains("Errored: 1") || stdout.contains("Errored: 2"))
            && stdout.contains("could not run cargo test")
            && stdout.contains("mutation area:"),
        "a retained command-start error must report its mutation area: {stdout}"
    );
    assert_eq!(
        mutarust_temp_entries(&temporary_root).len(),
        2,
        "retained error run must preserve mutation workspaces"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_applies_adaptive_cargo_controls() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let fake_cargo = root.join("adaptive-cargo");
    let record = root.join("adaptive-cargo-record");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\nprintf '%s\\n' \"$*\" >> \"$MUTARUST_CARGO_RECORD\"\ncase \" $* \" in\n  *\" --no-run \"*) exit 0 ;;\nesac\nif grep -q false checked/src/lib.rs; then\n  sleep 3\nelse\n  sleep 1\nfi\n",
    )
    .expect("adaptive Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("adaptive Cargo command must be executable");

    let output = Command::new(command_path(&install))
        .args([
            "--timeout-coefficient",
            "1.5",
            "--test-flags",
            "--package mutation-checked",
            "--test-recursive",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_CARGO_RECORD", &record)
        .output()
        .expect("installed mutarust must start adaptive run");

    assert!(
        output.status.success(),
        "adaptive run must complete: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("adaptive output must be UTF-8");
    assert!(
        stdout.contains("Errored: 2") && stdout.contains("timed out after 2 seconds"),
        "adaptive timeout must use the clean duration: {stdout}"
    );
    let record = fs::read_to_string(record).expect("Cargo record must be readable");
    assert!(
        record.lines().all(|line| {
            line.contains("--workspace") && line.contains("--package mutation-checked")
        }),
        "Cargo controls must apply to each Cargo command: {record}"
    );
}

#[test]
fn installed_command_tests_workspace_packages_recursively() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");

    let output = Command::new(command_path(&install))
        .args(["--test-recursive"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must start recursive test run");

    assert_eq!(
        output.status.code(),
        Some(3),
        "the failing workspace package must fail the clean test run"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("clean cargo test failed"),
        "recursive test selection must include the full workspace"
    );
}

#[test]
fn installed_command_rejects_incompatible_execution_controls() {
    let root = smoke_root();
    let install = install_command(&root);
    for (arguments, error) in [
        (
            vec!["--dry-run", "--no-exec"],
            "--dry-run and --no-exec cannot be used together",
        ),
        (
            vec!["--no-exec", "--exec", "true"],
            "--no-exec cannot be used with --exec",
        ),
        (
            vec!["--timeout", "1", "--timeout-coefficient", "1.5"],
            "--timeout-coefficient cannot be used with --timeout",
        ),
        (
            vec!["--exec", "true", "--timeout-coefficient", "1.5"],
            "--timeout-coefficient requires the Cargo test command",
        ),
        (
            vec!["--dry-run", "--test-recursive"],
            "--dry-run cannot be used with --test-recursive",
        ),
        (
            vec!["--dry-run", "--do-not-remove-tmp-folder"],
            "--dry-run cannot be used with --do-not-remove-tmp-folder",
        ),
        (
            vec!["--no-exec", "--timeout", "1"],
            "--no-exec cannot be used with --timeout",
        ),
        (
            vec!["--workers", "0"],
            "--workers requires a positive whole number",
        ),
        (
            vec!["--workers", "two"],
            "--workers requires a positive whole number",
        ),
        (
            vec!["--workers", "1", "--workers", "2"],
            "--workers can be supplied only once",
        ),
        (
            vec!["--dry-run", "--workers", "2"],
            "--dry-run cannot be used with --workers",
        ),
        (
            vec!["--dry-run", "--coverage"],
            "--dry-run cannot be used with --coverage",
        ),
        (
            vec!["--no-exec", "--per-test"],
            "--per-test cannot be used with --no-exec",
        ),
        (
            vec!["--exec", "true", "--coverage"],
            "--coverage requires the Cargo test command",
        ),
    ] {
        let output = Command::new(command_path(&install))
            .args(arguments)
            .output()
            .expect("installed mutarust must reject invalid controls");
        assert_eq!(output.status.code(), Some(3));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(error),
            "control error must explain the invalid combination"
        );
    }
}

#[cfg(unix)]
#[test]
fn installed_command_passes_test_flags_to_coverage_collection() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_coverage_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let fake_cargo = root.join("coverage-flags-cargo");
    let record = root.join("coverage-flags-record");
    let temporary_root = root.join("coverage-flags-temporary");
    fs::create_dir(&temporary_root).expect("coverage flags temporary root must be created");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\nif [ \"$1\" = \"llvm-cov\" ]; then\n  printf '%s\\n' \"$*\" >> \"$MUTARUST_COVERAGE_RECORD\"\n  output=\n  while [ \"$#\" -gt 0 ]; do\n    if [ \"$1\" = \"--output-path\" ]; then\n      output=$2\n      break\n    fi\n    shift\n  done\n  printf 'SF:%s\\nDA:1,1\\nDA:2,1\\nDA:3,0\\nend_of_record\\n' \"$MUTARUST_COVERAGE_SOURCE\" > \"$output\"\n  exit 0\nfi\nif ! grep -q false checked/src/lib.rs 2>/dev/null; then\n  exit 0\nfi\nexit 1\n",
    )
    .expect("coverage flags Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("coverage flags Cargo command must be executable");

    let output = Command::new(command_path(&install))
        .args([
            "--coverage",
            "--test-flags",
            "--lib",
            "--enable",
            "conditional/bool-literal",
            "--workers",
            "1",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_COVERAGE_SOURCE", &source)
        .env("MUTARUST_COVERAGE_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must collect coverage with test flags");

    assert!(
        output.status.success(),
        "coverage with --test-flags must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records = fs::read_to_string(&record).expect("llvm-cov argument records must exist");
    assert!(
        records.lines().any(|line| {
            line.contains("llvm-cov") && line.contains("--lib") && !line.contains("--exact")
        }),
        "normal coverage collection must receive --test-flags: {records}"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_collects_coverage_and_selects_covering_tests() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_coverage_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("coverage fixture source must be readable");
    let fake_cargo = root.join("coverage-cargo");
    let record = root.join("coverage-test-record");
    let temporary_root = root.join("coverage-temporary");
    fs::create_dir(&temporary_root).expect("coverage temporary root must be created");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\nif [ \"$1\" = \"llvm-cov\" ]; then\n  output=\n  while [ \"$#\" -gt 0 ]; do\n    if [ \"$1\" = \"--output-path\" ]; then\n      output=$2\n      break\n    fi\n    shift\n  done\n  if [ \"$MUTARUST_COVERAGE_MODE\" = \"missing\" ]; then\n    exit 0\n  fi\n  if [ \"$MUTARUST_COVERAGE_MODE\" = \"invalid\" ]; then\n    printf 'SF:%s\\nDA:zero,one\\nend_of_record\\n' \"$MUTARUST_COVERAGE_SOURCE\" > \"$output\"\n    exit 0\n  fi\n  case \" $* \" in\n    *\" --exact detects_detected \"*) data='DA:1,1' ;;\n    *\" --exact detects_escaped \"*) data='DA:2,1' ;;\n    *) data='DA:1,1\\nDA:2,1\\nDA:3,0' ;;\n  esac\n  printf 'SF:%s\\n%b\\nend_of_record\\n' \"$MUTARUST_COVERAGE_SOURCE\" \"$data\" > \"$output\"\n  exit 0\nfi\ncase \" $* \" in\n  *\" --list \"*) printf 'detects_detected: test\\ndetects_escaped: test\\n'; exit 0 ;;\nesac\nif ! grep -q false checked/src/lib.rs 2>/dev/null; then\n  exit 0\nfi\nif grep -q 'pub fn detected() -> bool { let value = false; value }' checked/src/lib.rs; then\n  mutant=detected\nelif grep -q 'pub fn escaped() -> bool { let value = false; value }' checked/src/lib.rs; then\n  mutant=escaped\nelif grep -q 'pub fn uncovered() -> bool { let value = false; value }' checked/src/lib.rs; then\n  mutant=uncovered\nelse\n  exit 94\nfi\nprintf '%s|%s\\n' \"$mutant\" \"$*\" >> \"$MUTARUST_COVERAGE_RECORD\"\ncase \" $* \" in\n  *\" --no-run \"*) exit 0 ;;\n  *\" --exact detects_detected \"*) exit 1 ;;\n  *\" --exact detects_escaped \"*) exit 0 ;;\n  *) exit 93 ;;\nesac\n",
    )
    .expect("coverage Cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("coverage Cargo command must be executable");

    let output = Command::new(command_path(&install))
        .args(["--coverage", "--per-test", "--workers", "1"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_COVERAGE_SOURCE", &source)
        .env("MUTARUST_COVERAGE_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must collect coverage");

    assert!(
        output.status.success(),
        "coverage mutation run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("coverage output must be UTF-8");
    assert!(
        stdout.contains("Killed: 1")
            && stdout.contains("Escaped: 1")
            && stdout.contains("Not covered: 1")
            && stdout.contains("Mutation score: 33.33%")
            && stdout.contains("Covered-code mutation score: 50.00%"),
        "coverage results must keep total and covered scores separate: {stdout}"
    );
    let records = fs::read_to_string(&record).expect("selected test records must exist");
    assert!(
        records.contains("detected|")
            && records.contains("--exact detects_detected")
            && records.contains("escaped|")
            && records.contains("--exact detects_escaped")
            && !records.contains("uncovered|"),
        "only mapped covered tests must run: {records}"
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert!(
        mutarust_temp_entries(&temporary_root).is_empty(),
        "coverage and mutation temporary data must be removed"
    );

    let failed_gate = Command::new(command_path(&install))
        .args(["--coverage", "--per-test", "--min-covered-msi", "51"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_COVERAGE_SOURCE", &source)
        .env("MUTARUST_COVERAGE_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must check covered score");
    assert_eq!(failed_gate.status.code(), Some(4));
    assert!(
        String::from_utf8_lossy(&failed_gate.stderr).contains("covered-code mutation score"),
        "covered score gate must explain failure"
    );

    let _ = fs::remove_file(&record);
    let invalid = Command::new(command_path(&install))
        .arg("--coverage")
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_COVERAGE_MODE", "invalid")
        .env("MUTARUST_COVERAGE_SOURCE", &source)
        .env("MUTARUST_COVERAGE_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must reject invalid coverage");
    assert_eq!(invalid.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("LLVM coverage"),
        "invalid coverage must have a clear diagnostic"
    );
    assert!(
        !record.exists(),
        "invalid coverage must stop before any mutant test can escape"
    );
    assert!(mutarust_temp_entries(&temporary_root).is_empty());

    let missing = Command::new(command_path(&install))
        .arg("--coverage")
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_COVERAGE_MODE", "missing")
        .env("MUTARUST_COVERAGE_SOURCE", &source)
        .env("MUTARUST_COVERAGE_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must reject missing coverage");
    assert_eq!(missing.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("could not read LLVM coverage data"),
        "missing coverage must have a clear diagnostic"
    );
    assert!(!record.exists());
    assert!(mutarust_temp_entries(&temporary_root).is_empty());
}

#[cfg(unix)]
#[test]
fn installed_command_isolates_full_and_per_test_coverage() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_shared_coverage_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("shared coverage source must be readable");
    let fake_cargo = root.join("shared-coverage-cargo");
    let record = root.join("shared-coverage-record");
    let temporary_root = root.join("shared-coverage-temporary");
    fs::create_dir(&temporary_root).expect("shared coverage temporary root must be created");
    fs::write(
        &fake_cargo,
        "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec \"$MUTARUST_REAL_CARGO\" \"$@\"\nfi\nall=\"$*\"\nif [ \"$1\" = \"llvm-cov\" ]; then\n  case \" $all \" in\n    *\" --exact \"*) [ \"$2\" = test ] || exit 95 ;;\n  esac\n  output=\n  while [ \"$#\" -gt 0 ]; do\n    if [ \"$1\" = \"--output-path\" ]; then\n      output=$2\n      break\n    fi\n    shift\n  done\n  touch Cargo.lock\n  case \" $all \" in\n    *\" --test left \"*\" --exact shared \"*) data='DA:1,1' ;;\n    *\" --test right \"*\" --exact shared \"*) data='DA:2,1' ;;\n    *\" --exact detects_left \"*) data='DA:3,1' ;;\n    *\" --exact detects_right \"*) data='DA:3,1' ;;\n    *) data='DA:1,1\\nDA:2,1\\nDA:3,1' ;;\n  esac\n  printf 'SF:%s\\n%b\\nend_of_record\\n' \"$MUTARUST_COVERAGE_SOURCE\" \"$data\" > \"$output\"\n  exit 0\nfi\ncase \" $all \" in\n  *\" --test left \"*\" --list \"*) printf 'shared: test\\ndetects_left: test\\n'; exit 0 ;;\n  *\" --test right \"*\" --list \"*) printf 'shared: test\\ndetects_right: test\\n'; exit 0 ;;\n  *\" --list \"*) exit 0 ;;\nesac\ncase \" $all \" in\n  *\" --no-run \"*) exit 0 ;;\nesac\nif grep -q 'pub fn first() -> bool { let value = false; value }' checked/src/lib.rs; then\n  mutant=first\nelif grep -q 'pub fn second() -> bool { let value = false; value }' checked/src/lib.rs; then\n  mutant=second\nelif grep -q 'pub fn shared() -> bool { let value = false; value }' checked/src/lib.rs; then\n  mutant=shared\nelse\n  exit 94\nfi\nprintf '%s|%s\\n' \"$mutant\" \"$all\" >> \"$MUTARUST_COVERAGE_RECORD\"\ncase \"$mutant|$all\" in\n  first*\" --test left \"*\" --exact shared \"*) exit 1 ;;\n  second*\" --test right \"*\" --exact shared \"*) exit 1 ;;\n  shared*\" --exact detects_left \"*) exit 0 ;;\n  shared*\" --exact detects_right \"*) exit 0 ;;\n  *) exit 93 ;;\nesac\n",
    )
    .expect("shared coverage Cargo command must be written");
    let fake_cargo_script =
        fs::read_to_string(&fake_cargo).expect("shared coverage Cargo command must be readable");
    let fake_cargo_script = fake_cargo_script
        .replacen(
            "if grep -q 'pub fn first() -> bool { let value = false; value }' checked/src/lib.rs; then",
            "case \" $all \" in\n  *\" --exact \"*) ;;\n  *) exit 0 ;;\nesac\nif grep -q 'pub fn first() -> bool { let value = false; value }' checked/src/lib.rs; then",
            1,
        )
        .replace(
            "shared*\" --exact detects_left \"*)",
            "shared*\" --exact detects_left\"*)",
        )
        .replace(
            "shared*\" --exact detects_right \"*)",
            "shared*\" --exact detects_right\"*)",
        );
    fs::write(&fake_cargo, fake_cargo_script)
        .expect("shared coverage Cargo command must accept the clean test");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("shared coverage Cargo command must be executable");

    let output = Command::new(command_path(&install))
        .args(["--coverage", "--per-test", "--workers", "1"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_REAL_CARGO", env!("CARGO"))
        .env("MUTARUST_COVERAGE_SOURCE", &source)
        .env("MUTARUST_COVERAGE_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must collect isolated shared coverage");

    assert!(
        output.status.success(),
        "shared coverage run must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("shared coverage output must be UTF-8");
    assert!(
        stdout.contains("Killed: 2")
            && stdout.contains("Escaped: 1")
            && stdout.contains("Not covered: 0")
            && stdout.contains("Mutation score: 66.67%")
            && stdout.contains("Covered-code mutation score: 66.67%"),
        "fully covered source must keep both scores: {stdout}"
    );
    let records = fs::read_to_string(&record).expect("shared coverage records must exist");
    let first = coverage_record(&records, "first");
    let second = coverage_record(&records, "second");
    let shared = records
        .lines()
        .filter(|line| line.starts_with("shared|"))
        .collect::<Vec<_>>();
    assert!(
        first.contains("--test left")
            && first.contains("--exact shared")
            && second.contains("--test right")
            && second.contains("--exact shared")
            && shared.len() == 2
            && shared
                .iter()
                .any(|line| line.contains("--exact detects_left"))
            && shared
                .iter()
                .any(|line| line.contains("--exact detects_right")),
        "per-test coverage must keep duplicate names separate and run all shared coverage tests: {records}"
    );
    assert!(
        !first.contains("--test right") && !second.contains("--test left"),
        "per-test coverage must not run a duplicate name from another target: {records}"
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert!(
        !fixture.join("Cargo.lock").exists(),
        "coverage collection must not write a lock file in the user workspace"
    );
    assert!(
        mutarust_temp_entries(&temporary_root).is_empty(),
        "isolated coverage data must be removed"
    );
}

#[cfg(unix)]
fn coverage_record<'a>(records: &'a str, mutant: &str) -> &'a str {
    records
        .lines()
        .find(|line| line.starts_with(&format!("{mutant}|")))
        .expect("coverage test record must exist")
}

#[cfg(unix)]
#[test]
fn installed_command_stops_test_at_timeout() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let fake_cargo = root.join("fake-cargo");
    let child_identifier = root.join("timed-out-child");
    let temporary_root = root.join("mutation-temporary");
    fs::create_dir(&temporary_root).expect("mutation temporary root must be created");
    fs::write(
        &fake_cargo,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec '{}' \"$@\"\nfi\nif ! grep -q false checked/src/lib.rs 2>/dev/null; then\n  exit 0\nfi\ncase \" $* \" in\n  *\" --no-run \"*) exit 0 ;;\nesac\nsleep 30 &\necho $! > \"$MUTARUST_TIMED_OUT_CHILD\"\nwait\n",
            env!("CARGO")
        ),
    )
    .expect("fake cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("fake cargo command must be executable");

    let started = std::time::Instant::now();
    let output = Command::new(command_path(&install))
        .args(["--timeout", "1"])
        .arg(&source)
        .current_dir(&*root)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_TIMED_OUT_CHILD", &child_identifier)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must start");

    assert!(
        output.status.success(),
        "timeout result must not stop the run: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(15),
        "each timed out test must stop promptly; elapsed: {elapsed:?}"
    );
    let stdout = String::from_utf8(output.stdout).expect("mutation output must be UTF-8");
    assert!(
        stdout.contains("Errored: 2") && stdout.contains("cargo test timed out after 1 seconds"),
        "timeouts must produce errored results with detail: {stdout}"
    );
    let child = fs::read_to_string(child_identifier)
        .expect("timed out child identifier must be written")
        .trim()
        .to_owned();
    assert!(
        process_has_stopped(&child),
        "the timeout must stop the test child process"
    );
    assert!(
        mutarust_temp_entries(&temporary_root).is_empty(),
        "the timeout must remove each mutation workspace"
    );
}

#[cfg(unix)]
#[test]
fn installed_command_runs_custom_commands_with_a_stable_contract() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("custom-command source must be readable");
    let command = root.join("custom-command");
    let record = root.join("custom-command-record");
    let child_identifier = root.join("custom-command-child");
    let temporary_root = root.join("custom-command-temporary");
    fs::create_dir(&temporary_root).expect("custom-command temporary root must be created");
    fs::write(
        &command,
        "#!/bin/sh\nif [ ! -f \"$MUTATE_ORIGINAL\" ] || [ ! -f \"$MUTATE_CHANGED\" ]; then\n  exit 9\nfi\nif cmp -s \"$MUTATE_ORIGINAL\" \"$MUTATE_CHANGED\"; then\n  exit 10\nfi\nprintf '%s\\n' \"$MUTATE_ORIGINAL\" \"$MUTATE_CHANGED\" \"$MUTATE_PACKAGE\" \"$MUTATE_TIMEOUT\" \"$TEST_RECURSIVE\" \"$MUTATE_VERBOSE\" \"$MUTATE_DEBUG\" \"$PWD\" > \"$MUTARUST_CUSTOM_RECORD\"\nif [ \"$MUTARUST_CUSTOM_WAIT\" = true ]; then\n  sleep 30 &\n  echo $! > \"$MUTARUST_CUSTOM_CHILD\"\n  wait\nfi\nexit \"${MUTARUST_CUSTOM_EXIT:-1}\"\n",
    )
    .expect("custom command must be written");
    fs::set_permissions(&command, fs::Permissions::from_mode(0o755))
        .expect("custom command must be executable");

    for (exit, state) in [
        ("0", "Killed"),
        ("1", "Escaped"),
        ("2", "Skipped"),
        ("3", "Errored"),
    ] {
        let output = Command::new(command_path(&install))
            .args([
                "--exec",
                command.to_str().expect("custom command path must be UTF-8"),
                "--exec-timeout",
                "5",
                "--test-recursive",
                "--verbose",
                "--debug",
            ])
            .arg(&source)
            .current_dir(&fixture)
            .env("MUTARUST_CUSTOM_EXIT", exit)
            .env("MUTARUST_CUSTOM_RECORD", &record)
            .env("TMPDIR", &temporary_root)
            .output()
            .expect("installed mutarust must start custom command");
        assert!(
            output.status.success(),
            "custom command status {exit} must complete: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("custom command output must be UTF-8");
        assert!(
            stdout.contains(&format!("{state}: 2")),
            "custom command status {exit} must map to {state}: {stdout}"
        );
        if exit == "3" {
            assert!(
                stdout.contains("custom command exited with status 3"),
                "unknown custom status must have clear detail: {stdout}"
            );
        }
    }

    let values = fs::read_to_string(&record)
        .expect("custom command must record its environment")
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(
        values.len(),
        8,
        "custom command must receive all contract values"
    );
    assert_ne!(values[0], source.display().to_string());
    assert_ne!(values[1], source.display().to_string());
    assert_eq!(values[2], "mutation-checked");
    assert_eq!(values[3], "5");
    assert_eq!(values[4], "true");
    assert_eq!(values[5], "true");
    assert_eq!(values[6], "true");
    let temporary_root =
        fs::canonicalize(&temporary_root).expect("custom-command temporary root must resolve");
    assert!(
        values[7].starts_with(
            temporary_root
                .to_str()
                .expect("temporary path must be UTF-8")
        ),
        "custom command must run in an isolated workspace: {}",
        values[7]
    );

    let missing = Command::new(command_path(&install))
        .args([
            "--exec",
            root.join("missing-custom-command")
                .to_str()
                .expect("missing command path must be UTF-8"),
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject a missing custom command");
    assert_eq!(missing.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("custom command"),
        "missing custom command must have a clear error"
    );

    let invalid = Command::new(command_path(&install))
        .args(["--exec", "'"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject an invalid custom command");
    assert_eq!(invalid.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("custom command"),
        "invalid custom command must have a clear error"
    );

    let non_executable = root.join("non-executable-custom-command");
    fs::write(&non_executable, "#!/bin/sh\nexit 1\n")
        .expect("non-executable custom command must be written");
    fs::set_permissions(&non_executable, fs::Permissions::from_mode(0o600))
        .expect("non-executable custom command permissions must be set");
    let non_executable = Command::new(command_path(&install))
        .args([
            "--exec",
            non_executable
                .to_str()
                .expect("non-executable command path must be UTF-8"),
        ])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject a non-executable custom command");
    assert_eq!(non_executable.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&non_executable.stderr).contains("custom command"),
        "a non-executable command must have a clear error"
    );

    let started = std::time::Instant::now();
    let timed_out = Command::new(command_path(&install))
        .args([
            "--exec",
            command.to_str().expect("custom command path must be UTF-8"),
            "--exec-timeout",
            "1",
        ])
        .arg(&source)
        .current_dir(&fixture)
        .env("MUTARUST_CUSTOM_WAIT", "true")
        .env("MUTARUST_CUSTOM_CHILD", &child_identifier)
        .env("MUTARUST_CUSTOM_RECORD", &record)
        .env("TMPDIR", &temporary_root)
        .output()
        .expect("installed mutarust must start timed custom command");
    assert!(timed_out.status.success());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "custom-command timeout must stop promptly"
    );
    let stdout = String::from_utf8(timed_out.stdout).expect("timeout output must be UTF-8");
    assert!(
        stdout.contains("Errored: 2")
            && stdout.contains("custom command timed out after 1 seconds"),
        "custom-command timeout must produce errored results: {stdout}"
    );
    let child = fs::read_to_string(&child_identifier)
        .expect("timed custom command child must be written")
        .trim()
        .to_owned();
    assert!(
        process_has_stopped(&child),
        "custom-command timeout must stop child processes"
    );
    assert!(
        mutarust_temp_entries(&temporary_root).is_empty(),
        "custom-command workspaces must be removed"
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
}

#[cfg(unix)]
fn process_has_stopped(identifier: &str) -> bool {
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", identifier])
        .output()
        .expect("process state check must start");
    let state = String::from_utf8_lossy(&output.stdout);
    state.trim().is_empty() || state.trim_start().starts_with('Z')
}

#[cfg(unix)]
#[test]
fn installed_command_interrupts_custom_command_children() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let source_before = fs::read(&source).expect("interrupt source must be readable");
    let custom_command = root.join("interrupt-custom-command");
    let command_identifier = root.join("interrupt-custom-command-identifier");
    let child_identifier = root.join("interrupt-custom-command-child");
    let temporary_root = root.join("interrupt-custom-command-temporary");
    fs::create_dir(&temporary_root).expect("mutation temporary root must be created");
    fs::write(
        &custom_command,
        "#!/bin/sh\necho $$ > \"$MUTARUST_INTERRUPTED_CUSTOM_COMMAND\"\nsleep 30 &\necho $! > \"$MUTARUST_INTERRUPTED_CUSTOM_CHILD\"\nwait\n",
    )
    .expect("custom command must be written");
    fs::set_permissions(&custom_command, fs::Permissions::from_mode(0o755))
        .expect("custom command must be executable");

    let mut command = Command::new(command_path(&install));
    let process = command
        .args([
            "--exec",
            custom_command
                .to_str()
                .expect("custom command path must be UTF-8"),
        ])
        .arg(&source)
        .current_dir(&fixture)
        .env("MUTARUST_INTERRUPTED_CUSTOM_COMMAND", &command_identifier)
        .env("MUTARUST_INTERRUPTED_CUSTOM_CHILD", &child_identifier)
        .env("TMPDIR", &temporary_root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("installed mutarust must start");
    wait_for_file(&command_identifier, "interrupted custom command must start");
    wait_for_file(&child_identifier, "interrupted custom child must start");
    let signal = Command::new("kill")
        .args(["-INT", &process.id().to_string()])
        .status()
        .expect("interrupt command must start");
    assert!(signal.success(), "interrupt command must succeed");

    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(process.wait_with_output());
    });
    let output = receiver
        .recv_timeout(std::time::Duration::from_secs(4))
        .expect("interrupted mutarust must stop promptly")
        .expect("installed mutarust must stop");
    assert!(
        !output.status.success(),
        "an interrupted mutation run must fail"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("mutation run interrupted"),
        "the interrupt diagnostic must be clear"
    );
    let custom_command = fs::read_to_string(&command_identifier)
        .expect("interrupted custom command identifier must be written")
        .trim()
        .to_owned();
    let child = fs::read_to_string(&child_identifier)
        .expect("interrupted custom child identifier must be written")
        .trim()
        .to_owned();
    assert!(
        process_has_stopped(&custom_command),
        "the interrupt must stop the custom command"
    );
    assert!(
        process_has_stopped(&child),
        "the interrupt must stop the custom command child"
    );
    assert!(
        mutarust_temp_entries(&temporary_root).is_empty(),
        "the interrupt must remove each mutation workspace"
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
}

#[cfg(unix)]
#[test]
fn installed_command_stops_test_at_interrupt() {
    use std::os::unix::fs::PermissionsExt;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let tracked_test = fixture.join("checked").join("tests").join("mutation.rs");
    let untracked = fixture.join("interrupt-notes.txt");
    run_git(&fixture, &["init"]);
    run_git(
        &fixture,
        &["config", "user.email", "mutarust@example.invalid"],
    );
    run_git(&fixture, &["config", "user.name", "Mutarust Test"]);
    run_git(&fixture, &["add", "."]);
    run_git(&fixture, &["commit", "-m", "fixture"]);
    fs::write(
        &source,
        "pub fn checked() -> bool { let value = true; value }\npub fn unchecked() -> bool { let value = true; value }\n// interrupted source change\n",
    )
    .expect("interrupted source change must be written");
    fs::write(
        &tracked_test,
        "#[test]\nfn detects_checked_value() {\n    assert!(mutation_checked::checked());\n}\n// interrupted test change\n",
    )
    .expect("interrupted test change must be written");
    fs::write(&untracked, "untracked interrupt data\n")
        .expect("untracked interrupt data must be written");
    let status_before = git_status(&fixture);
    let source_before = fs::read(&source).expect("interrupted source must be readable");
    let test_before = fs::read(&tracked_test).expect("interrupted test must be readable");
    let untracked_before = fs::read(&untracked).expect("interrupt data must be readable");
    let fake_cargo = root.join("interrupted-cargo");
    let cargo_identifier = root.join("interrupted-cargo-identifier");
    let temporary_root = root.join("mutation-temporary");
    fs::create_dir(&temporary_root).expect("mutation temporary root must be created");
    fs::write(
        &fake_cargo,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"metadata\" ]; then\n  exec '{}' \"$@\"\nfi\nif ! grep -q false checked/src/lib.rs 2>/dev/null; then\n  exit 0\nfi\nif [ \"$(grep -c false checked/src/lib.rs)\" -ne 1 ]; then\n  exit 93\nfi\ncase \" $* \" in\n  *\" --no-run \"*) exit 0 ;;\nesac\necho $$ >> \"$MUTARUST_INTERRUPTED_CARGO\"\nsleep 30\n",
            env!("CARGO")
        ),
    )
    .expect("fake cargo command must be written");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("fake cargo command must be executable");

    let mut command = Command::new(command_path(&install));
    let process = command
        .args(["--workers", "2"])
        .arg(&source)
        .current_dir(&fixture)
        .env("CARGO", &fake_cargo)
        .env("MUTARUST_INTERRUPTED_CARGO", &cargo_identifier)
        .env("TMPDIR", &temporary_root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("installed mutarust must start");
    wait_for_file_lines(
        &cargo_identifier,
        2,
        "parallel interrupted Cargo processes must start",
    );
    let signal = Command::new("kill")
        .args(["-INT", &process.id().to_string()])
        .status()
        .expect("interrupt command must start");
    assert!(signal.success(), "interrupt command must succeed");

    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(process.wait_with_output());
    });
    let output = receiver
        .recv_timeout(std::time::Duration::from_secs(4))
        .expect("interrupted mutarust must stop promptly")
        .expect("installed mutarust must stop");
    assert!(
        !output.status.success(),
        "an interrupted mutation run must fail"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("mutation run interrupted"),
        "the interrupt diagnostic must be clear"
    );
    let cargo_processes = fs::read_to_string(&cargo_identifier)
        .expect("interrupted Cargo identifiers must be written");
    for cargo in cargo_processes.lines() {
        assert!(
            process_has_stopped(cargo),
            "the interrupt must stop each Cargo process"
        );
    }
    assert!(
        mutarust_temp_entries(&temporary_root).is_empty(),
        "the interrupt must remove each mutation workspace"
    );
    assert_eq!(git_status(&fixture), status_before);
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert_eq!(fs::read(&tracked_test).unwrap(), test_before);
    assert_eq!(fs::read(&untracked).unwrap(), untracked_before);
}

#[cfg(windows)]
#[test]
fn installed_command_stops_test_at_interrupt() {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
    use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_mutation_fixture(&root);
    let source = fixture.join("checked").join("src").join("lib.rs");
    let test = fixture.join("checked").join("tests").join("mutation.rs");
    let marker = root.join("windows-interrupt-workspace");
    fs::write(
        &source,
        "pub fn checked() -> bool { let value = true; value }\n",
    )
    .expect("interrupt source must be written");
    fs::write(
        &test,
        "#[test]\nfn blocks_on_the_mutant() {\n    if !mutation_checked::checked() {\n        std::fs::write(std::env::var_os(\"MUTARUST_INTERRUPT_MARKER\").unwrap(), env!(\"CARGO_MANIFEST_DIR\")).unwrap();\n        std::thread::sleep(std::time::Duration::from_secs(30));\n    }\n}\n",
    )
    .expect("interrupt test must be written");
    let source_before = fs::read(&source).expect("interrupt source must be readable");
    let test_before = fs::read(&test).expect("interrupt test must be readable");

    let mut command = Command::new(command_path(&install));
    let process = command
        .arg(&source)
        .current_dir(&fixture)
        .env("MUTARUST_INTERRUPT_MARKER", &marker)
        .creation_flags(CREATE_NEW_PROCESS_GROUP)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("installed mutarust must start");
    wait_for_file(&marker, "interrupted Cargo test must start");
    let generated = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, process.id()) };
    assert_ne!(generated, 0, "console interrupt must be generated");

    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(process.wait_with_output());
    });
    let output = receiver
        .recv_timeout(std::time::Duration::from_secs(4))
        .expect("interrupted mutarust must stop promptly")
        .expect("installed mutarust must stop");
    assert!(
        !output.status.success(),
        "an interrupted mutation run must fail"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("mutation run interrupted"),
        "the interrupt diagnostic must be clear"
    );
    let workspace = PathBuf::from(
        fs::read_to_string(&marker).expect("mutation workspace marker must be readable"),
    );
    assert!(
        !workspace.exists(),
        "the interrupt must remove the mutation workspace"
    );
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert_eq!(fs::read(&test).unwrap(), test_before);
}

#[test]
fn packaged_library_builds_a_custom_mutator() {
    let root = smoke_root();
    let package = package_crate(&root.join("package-target"));
    let downstream = root.join("downstream");
    fs::create_dir_all(downstream.join("src"))
        .expect("downstream source directory must be created");
    fs::write(
        downstream.join("Cargo.toml"),
        format!(
            "[package]\nname = \"downstream\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nmutarust = {{ path = \"{}\" }}\n",
            package.display()
        ),
    )
    .expect("downstream manifest must be written");
    fs::write(
        downstream.join("src").join("main.rs"),
        "use mutarust::{Mutation, Mutator, Registry, RegistryBuilder};\n\nstruct Custom;\nstruct Invalid;\n\nimpl Mutator for Custom {\n    fn name(&self) -> &str { \"custom/no-op\" }\n\n    fn mutations(&self, _source: &str) -> Vec<Mutation> { Vec::new() }\n}\n\nimpl Mutator for Invalid {\n    fn name(&self) -> &str { \"Custom\" }\n\n    fn mutations(&self, _source: &str) -> Vec<Mutation> { Vec::new() }\n}\n\nfn mutate(registry: &Registry, source: &str) -> String {\n    let mutation = registry.get(\"conditional/bool-literal\").expect(\"built-in mutator must exist\").mutations(source).pop().expect(\"boolean must mutate\");\n    mutation.apply(source).expect(\"mutation must apply\")\n}\n\nfn main() {\n    let registry = RegistryBuilder::with_builtins().register(Custom).expect(\"custom mutator must register\").build();\n    assert_eq!(registry.names().collect::<Vec<_>>(), vec![\"arithmetic/assign_invert\", \"arithmetic/assignment\", \"arithmetic/base\", \"arithmetic/bitwise\", \"arithmetic/negate\", \"branch/case\", \"branch/else\", \"branch/if\", \"composite/field-clear\", \"concurrency/goroutine-remove\", \"conditional/bool-literal\", \"conditional/negated\", \"conditional/not\", \"custom/no-op\", \"expression/comparison\", \"expression/context-nil\", \"expression/error-guard\", \"expression/errorf-wrap\", \"expression/logical\", \"expression/recover-clear\", \"expression/remove\", \"expression/string-literal\", \"loop/break\", \"loop/condition\", \"loop/range_break\", \"numbers/decrementer\", \"numbers/float-negate\", \"numbers/incrementer\", \"select/case-remove\", \"select/default-remove\", \"statement/defer-remove\", \"statement/remove\", \"statement/remove-self-assign\", \"statement/return\"]);\n    let duplicate = RegistryBuilder::new().register(Custom).expect(\"first custom mutator must register\").register(Custom).err().expect(\"duplicate must fail\");\n    assert_eq!(duplicate.to_string(), \"duplicate mutator name: custom/no-op\");\n    let invalid = RegistryBuilder::new().register(Invalid).err().expect(\"invalid name must fail\");\n    assert_eq!(invalid.to_string(), \"invalid mutator name: Custom\");\n    assert_eq!(mutate(&registry, \"fn enabled() -> bool { let enabled = true; enabled }\"), \"fn enabled() -> bool { let enabled = false; enabled }\");\n    assert_eq!(mutate(&registry, \"fn enabled() -> bool { let label = \\\"é\\\"; let enabled = true; enabled }\"), \"fn enabled() -> bool { let label = \\\"é\\\"; let enabled = false; enabled }\");\n    assert!(registry.get(\"conditional/bool-literal\").unwrap().mutations(\"fn check() { assert!(true); }\").is_empty());\n    println!(\"custom mutator works\");\n}\n",
    )
    .expect("downstream source must be written");

    let output = Command::new(env!("CARGO"))
        .args(["run", "--quiet"])
        .current_dir(&downstream)
        .output()
        .expect("downstream command must start");

    assert!(
        output.status.success(),
        "downstream command must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)
            .expect("downstream output must be UTF-8")
            .trim(),
        "custom mutator works"
    );
}

#[test]
fn packaged_library_runs_one_duplicate_custom_mutation() {
    let root = smoke_root();
    let package = package_crate(&root.join("package-target"));
    let downstream = root.join("downstream");
    fs::create_dir_all(downstream.join("src"))
        .expect("downstream source directory must be created");
    fs::write(downstream.join("src").join("one.rs"), "pub fn one() {}\n")
        .expect("first duplicate source must be written");
    fs::write(downstream.join("src").join("two.rs"), "pub fn two() {}\n")
        .expect("second duplicate source must be written");
    fs::write(
        downstream.join("Cargo.toml"),
        format!(
            "[package]\nname = \"duplicate-downstream\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nmutarust = {{ path = \"{}\" }}\n",
            package.display()
        ),
    )
    .expect("downstream manifest must be written");
    // The space keeps each duplicate a real source change, so the plan does
    // not drop the identical mutations as no-op mutants.
    fs::write(
        downstream.join("src").join("main.rs"),
        "use mutarust::{Mutation, Mutator, RegistryBuilder};\n\nmod one;\nmod two;\n\nstruct Duplicate;\nstruct Twin;\n\nimpl Mutator for Duplicate {\n    fn name(&self) -> &str { \"custom/duplicate\" }\n\n    fn mutations(&self, _source: &str) -> Vec<Mutation> {\n        vec![Mutation::new(0..0, \" \"), Mutation::new(0..0, \" \")]\n    }\n}\n\nimpl Mutator for Twin {\n    fn name(&self) -> &str { \"custom/twin\" }\n\n    fn mutations(&self, _source: &str) -> Vec<Mutation> {\n        vec![Mutation::new(0..0, \" \")]\n    }\n}\n\nfn main() {\n    let root = env!(\"CARGO_MANIFEST_DIR\");\n    let sources = vec![format!(\"{root}/src/one.rs\"), format!(\"{root}/src/two.rs\")];\n    let registry = RegistryBuilder::new().register(Duplicate).expect(\"first mutator must register\").register(Twin).expect(\"second mutator must register\").build();\n    let run = mutarust::run_mutation_tests(&sources, &registry).expect(\"mutation run must work\");\n    assert_eq!(run.results().len(), 2);\n    assert!(run.results().iter().all(|result| result.mutator == \"custom/duplicate\"));\n    println!(\"duplicate mutations use source identity\");\n}\n",
    )
    .expect("downstream source must be written");

    let output = Command::new(env!("CARGO"))
        .args(["run", "--quiet"])
        .current_dir(&downstream)
        .output()
        .expect("downstream command must start");

    assert!(
        output.status.success(),
        "downstream command must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)
            .expect("downstream output must be UTF-8")
            .trim(),
        "duplicate mutations use source identity"
    );
}

#[test]
fn installed_command_lists_production_sources() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = write_fixture(&root);

    let source_file = fixture.join("src").join("math.rs");
    let from_file = list_files(&install, &fixture, &[source_file.as_os_str()]);
    assert_eq!(from_file, source_file.display().to_string());

    let source_directory = fixture.join("src");
    let expected_direct = format!(
        "{}\n{}",
        source_directory.join("lib.rs").display(),
        source_file.display()
    );
    let from_directory = list_files(&install, &fixture, &[source_directory.as_os_str()]);
    assert_eq!(from_directory, expected_direct);

    let recursive_directory = source_directory.join("...");
    let expected_recursive = format!(
        "{}\n{}\n{}",
        source_directory.join("lib.rs").display(),
        source_file.display(),
        source_directory.join("nested").join("inside.rs").display()
    );
    let from_recursive_directory =
        list_files(&install, &fixture, &[recursive_directory.as_os_str()]);
    assert_eq!(from_recursive_directory, expected_recursive);

    let from_current_directory = list_files(&install, &fixture, &[]);
    assert_eq!(from_current_directory, expected_recursive);

    let vendor_source = fixture.join("vendor").join("dependency.rs");
    let from_vendor = list_files(&install, &fixture, &[fixture.join("vendor").as_os_str()]);
    assert_eq!(from_vendor, vendor_source.display().to_string());
    let vendor_test = fixture
        .join("vendor")
        .join("crate")
        .join("tests")
        .join("case.rs");
    let recursive_vendor = list_files(
        &install,
        &fixture,
        &[fixture.join("vendor").join("...").as_os_str()],
    );
    assert_eq!(
        recursive_vendor,
        format!("{}\n{}", vendor_test.display(), vendor_source.display())
    );

    let excluded_test = fixture.join("tests").join("integration.rs");
    let explicit_test = list_files(&install, &fixture, &[excluded_test.as_os_str()]);
    assert_eq!(explicit_test, excluded_test.display().to_string());
    let explicit_test_directory =
        list_files(&install, &fixture, &[fixture.join("tests").as_os_str()]);
    let explicit_test_helper = fixture.join("tests").join("example_test.rs");
    assert_eq!(
        explicit_test_directory,
        format!(
            "{}\n{}",
            explicit_test_helper.display(),
            excluded_test.display()
        )
    );
    let explicit_test_package = write_explicit_test_package(&fixture);
    let explicit_test_package_target = explicit_test_package.join("...");
    let from_explicit_test_package = list_files(
        &install,
        &fixture,
        &[explicit_test_package_target.as_os_str()],
    );
    assert_eq!(
        from_explicit_test_package,
        format!(
            "{}\n{}",
            explicit_test_package.join("src").join("lib.rs").display(),
            explicit_test_package
                .join("tests")
                .join("integration.rs")
                .display()
        )
    );
    let explicit_test_file = fixture.join("src").join("math_test.rs");
    let from_explicit_test_file = list_files(&install, &fixture, &[explicit_test_file.as_os_str()]);
    assert_eq!(
        from_explicit_test_file,
        explicit_test_file.display().to_string()
    );
    let nested_test_directory = fixture.join("tests").join("support");
    let nested_test_file = nested_test_directory.join("nested_test.rs");
    let from_nested_test_directory =
        list_files(&install, &fixture, &[nested_test_directory.as_os_str()]);
    assert_eq!(
        from_nested_test_directory,
        nested_test_file.display().to_string()
    );

    let from_package = list_files(&install, &fixture, &["sample".as_ref()]);
    assert_eq!(from_package, expected_direct);

    let from_recursive_package = list_files(&install, &fixture, &["sample...".as_ref()]);
    assert_eq!(from_recursive_package, expected_recursive);

    let workspace = write_workspace_fixture(&root);
    let alpha = workspace.join("alpha");
    let beta = workspace.join("beta");
    let windows_source = cfg!(windows)
        .then(|| {
            format!(
                "\n{}",
                alpha.join("source").join("windows_only.rs").display()
            )
        })
        .unwrap_or_default();
    let alpha_source_count = 10 + usize::from(cfg!(windows));
    let alpha_recursive_source_count = 7 + usize::from(cfg!(windows));
    let workspace_direct = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}{}\n{}\n{}\n{}",
        alpha.join("bin").join("cli_test.rs").display(),
        alpha.join("source").join("debug_only.rs").display(),
        alpha.join("source").join("entry.rs").display(),
        alpha.join("source").join("helper.rs").display(),
        alpha
            .join("source")
            .join("nested")
            .join("custom.rs")
            .display(),
        alpha
            .join("source")
            .join("nested")
            .join("production_feature.rs")
            .display(),
        alpha.join("source").join("switch.rs").display(),
        windows_source,
        alpha
            .join("tests")
            .join("nested")
            .join("helper.rs")
            .display(),
        alpha
            .join("tests")
            .join("nested")
            .join("selected.rs")
            .display(),
        beta.join("src").join("lib.rs").display(),
    );
    let from_workspace = list_files(&install, &workspace, &[workspace.as_os_str()]);
    assert_eq!(from_workspace, workspace_direct);
    assert!(
        !alpha.join("build-script-ran").exists(),
        "source listing must not run the package build script"
    );

    let workspace_recursive = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}{}\n{}\n{}\n{}",
        alpha.join("bin").join("cli_test.rs").display(),
        alpha.join("source").join("debug_only.rs").display(),
        alpha.join("source").join("entry.rs").display(),
        alpha.join("source").join("helper.rs").display(),
        alpha
            .join("source")
            .join("nested")
            .join("custom.rs")
            .display(),
        alpha
            .join("source")
            .join("nested")
            .join("inside.rs")
            .display(),
        alpha
            .join("source")
            .join("nested")
            .join("production_feature.rs")
            .display(),
        alpha.join("source").join("switch.rs").display(),
        windows_source,
        alpha
            .join("tests")
            .join("nested")
            .join("helper.rs")
            .display(),
        alpha
            .join("tests")
            .join("nested")
            .join("selected.rs")
            .display(),
        beta.join("src").join("lib.rs").display(),
    );
    let from_recursive_workspace =
        list_files(&install, &workspace, &[workspace.join("...").as_os_str()]);
    assert_eq!(from_recursive_workspace, workspace_recursive);

    let from_alpha_source = list_files(
        &install,
        &workspace,
        &[alpha.join("source").join("...").as_os_str()],
    );
    assert_eq!(
        from_alpha_source,
        workspace_recursive
            .lines()
            .skip(1)
            .take(alpha_recursive_source_count)
            .collect::<Vec<_>>()
            .join("\n")
    );

    let from_alpha_directory = list_files(
        &install,
        &workspace,
        &[workspace.join("alpha").join("...").as_os_str()],
    );
    assert_eq!(
        from_alpha_directory,
        workspace_recursive
            .lines()
            .take(alpha_source_count)
            .collect::<Vec<_>>()
            .join("\n")
    );

    let from_custom_package = list_files(&install, &workspace, &["alpha...".as_ref()]);
    assert_eq!(
        from_custom_package,
        workspace_recursive
            .lines()
            .take(alpha_source_count)
            .collect::<Vec<_>>()
            .join("\n")
    );

    let plain = root.join("plain");
    fs::create_dir_all(plain.join("src")).expect("plain source directory must be created");
    let plain_source_path = plain.join("src").join("plain.rs");
    fs::write(&plain_source_path, "pub fn plain() {}\n").expect("plain source must be written");
    let plain_source = fs::canonicalize(plain_source_path).expect("plain source must resolve");
    let from_plain_directory = list_files(&install, &plain, &["src".as_ref()]);
    assert_eq!(from_plain_directory, plain_source.display().to_string());

    let configured_target = write_configured_target_fixture(&root);
    let configured_library_source = configured_target.join("src").join("lib.rs");
    let windows_source = configured_target.join("src").join("windows.rs");
    let from_configured_target = list_files(&install, &configured_target, &[]);
    assert_eq!(
        from_configured_target,
        format!(
            "{}\n{}",
            configured_library_source.display(),
            windows_source.display()
        ),
        "Cargo build target must select the target source"
    );

    let configured_target_precedence = write_target_precedence_fixture(&root);
    let precedence_library_source = configured_target_precedence.join("src").join("lib.rs");
    let precedence_source = configured_target_precedence.join("src").join("windows.rs");
    let from_precedence_fixture = list_files(&install, &configured_target_precedence, &[]);
    assert_eq!(
        from_precedence_fixture,
        format!(
            "{}\n{}",
            precedence_library_source.display(),
            precedence_source.display()
        ),
        "extensionless Cargo config must take precedence"
    );

    let configured_target_array = write_target_array_fixture(&root);
    let array_fallback_source = configured_target_array
        .join("src")
        .join("fallback_platform.rs");
    let array_unix_source = configured_target_array.join("src").join("unix.rs");
    let array_unix_path_source = configured_target_array.join("src").join("unix_path.rs");
    let array_windows_source = configured_target_array.join("src").join("windows.rs");
    let array_windows_default_source = configured_target_array
        .join("src")
        .join("windows_default.rs");
    let array_windows_fallback_source = configured_target_array
        .join("src")
        .join("windows_fallback_path.rs");
    let array_windows_path_source = configured_target_array.join("src").join("windows_path.rs");
    let from_array_fixture = list_files(&install, &configured_target_array, &[]);
    assert_eq!(
        from_array_fixture,
        format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            array_fallback_source.display(),
            configured_target_array
                .join("src")
                .join("impossible.rs")
                .display(),
            configured_target_array
                .join("src")
                .join("impossible_attributes.rs")
                .display(),
            configured_target_array.join("src").join("lib.rs").display(),
            configured_target_array
                .join("src")
                .join("unavailable_child.rs")
                .display(),
            array_unix_source.display(),
            array_unix_path_source.display(),
            array_windows_source.display(),
            array_windows_default_source.display(),
            array_windows_fallback_source.display(),
            configured_target_array
                .join("src")
                .join("windows_parent.rs")
                .display(),
            array_windows_path_source.display()
        ),
        "each configured Cargo target must select module paths"
    );

    let host_tuple_target = write_host_tuple_target_fixture(&root);
    let host_tuple_library_source = host_tuple_target.join("src").join("lib.rs");
    let host_tuple_windows_source = host_tuple_target.join("src").join("windows.rs");
    let from_host_tuple_target = list_files(&install, &host_tuple_target, &[]);
    let host_tuple_expected = if cfg!(windows) {
        format!(
            "{}\n{}",
            host_tuple_library_source.display(),
            host_tuple_windows_source.display()
        )
    } else {
        format!(
            "{}\n{}\n{}",
            host_tuple_library_source.display(),
            host_tuple_target.join("src").join("unix.rs").display(),
            host_tuple_windows_source.display()
        )
    };
    assert_eq!(
        from_host_tuple_target, host_tuple_expected,
        "host-tuple must preserve other configured targets"
    );

    let included_target = write_included_target_fixture(&root);
    let included_library_source = included_target.join("src").join("lib.rs");
    let included_windows_source = included_target.join("src").join("windows.rs");
    let from_included_target = list_files(&install, &included_target, &[]);
    assert_eq!(
        from_included_target,
        format!(
            "{}\n{}",
            included_library_source.display(),
            included_windows_source.display()
        ),
        "included Cargo configuration must select the target source"
    );

    let from_external_directory = list_files(&install, &root, &[included_target.as_os_str()]);
    assert_eq!(
        from_external_directory,
        format!(
            "{}\n{}",
            included_library_source.display(),
            included_windows_source.display()
        ),
        "a selected project must use its Cargo configuration"
    );

    let diamond_include = write_diamond_include_fixture(&root);
    let diamond_library_source = diamond_include.join("src").join("lib.rs");
    let diamond_windows_source = diamond_include.join("src").join("windows.rs");
    let from_diamond_include = list_files(&install, &diamond_include, &[]);
    assert_eq!(
        from_diamond_include,
        format!(
            "{}\n{}",
            diamond_library_source.display(),
            diamond_windows_source.display()
        ),
        "Cargo configuration includes may share an included file"
    );

    let invalid_include = write_invalid_include_fixture(&root);
    let invalid_include_error = list_files_error(&install, &invalid_include);
    assert!(
        invalid_include_error.contains("include path must end in .toml"),
        "non-TOML Cargo includes must fail discovery"
    );
    let environment_invalid_include_error =
        list_files_error_with_build_target(&install, &invalid_include);
    assert!(
        environment_invalid_include_error.contains("include path must end in .toml"),
        "CARGO_BUILD_TARGET must not skip Cargo configuration validation"
    );

    let missing_include = write_missing_include_fixture(&root, false);
    let missing_include_error = list_files_error(&install, &missing_include);
    assert!(
        missing_include_error.contains("cannot read Cargo configuration"),
        "required missing Cargo includes must fail discovery"
    );

    let optional_include = write_missing_include_fixture(&root, true);
    let optional_library_source = optional_include.join("src").join("lib.rs");
    let optional_host_source = optional_include.join("src").join(if cfg!(windows) {
        "windows.rs"
    } else {
        "unix.rs"
    });
    let from_optional_include = list_files(&install, &optional_include, &[]);
    assert_eq!(
        from_optional_include,
        format!(
            "{}\n{}",
            optional_library_source.display(),
            optional_host_source.display()
        ),
        "optional missing Cargo includes must not set a target"
    );

    let optional_directory_include = write_optional_directory_include_fixture(&root);
    let optional_directory_error = list_files_error(&install, &optional_directory_include);
    assert!(
        optional_directory_error.contains("cannot read Cargo configuration"),
        "an optional Cargo include directory must fail discovery"
    );

    for invalid_target in [
        write_target_configuration_fixture(&root, "invalid-target", "not-a-real-target"),
        write_target_configuration_fixture(&root, "missing-custom-target", "targets/missing.json"),
    ] {
        let invalid_target_error = list_files_error(&install, &invalid_target);
        assert!(
            invalid_target_error.contains("cannot read Rust compiler configuration for target"),
            "invalid Cargo targets must fail discovery"
        );
    }

    let target_type_conflict = write_target_type_conflict_fixture(&root);
    let target_type_conflict_error = list_files_error(&install, &target_type_conflict);
    assert!(
        target_type_conflict_error.contains("build.target must have one type"),
        "mixed Cargo target configuration types must fail discovery"
    );

    let workspace_configuration = write_workspace_configuration_fixture(&root);
    let workspace_member = workspace_configuration.join("member");
    let workspace_library_source = workspace_member.join("src").join("lib.rs");
    let workspace_source = workspace_member.join("src").join(if cfg!(windows) {
        "unix.rs"
    } else {
        "windows.rs"
    });
    let from_configured_workspace = list_files(
        &install,
        &workspace_configuration,
        &[workspace_configuration.as_os_str()],
    );
    assert_eq!(
        from_configured_workspace,
        format!(
            "{}\n{}",
            workspace_library_source.display(),
            workspace_source.display()
        ),
        "workspace source selection must use the workspace Cargo configuration"
    );
    let from_configured_workspace_package = list_files(
        &install,
        &workspace_configuration,
        &["workspace-config-member".as_ref()],
    );
    assert_eq!(
        from_configured_workspace_package,
        format!(
            "{}\n{}",
            workspace_library_source.display(),
            workspace_source.display()
        ),
        "workspace package selection must use the workspace Cargo configuration"
    );

    let custom_target = write_ancestor_custom_target_fixture(&root);
    let custom_library_source = custom_target.join("src").join("lib.rs");
    let custom_windows_source = custom_target.join("src").join("windows.rs");
    let custom_windows_family_source = custom_target.join("src").join("windows_family.rs");
    let custom_atomic_source = custom_target.join("src").join("atomic.rs");
    let from_custom_target = list_files(&install, &custom_target, &[]);
    assert_eq!(
        from_custom_target,
        format!(
            "{}\n{}\n{}\n{}",
            custom_atomic_source.display(),
            custom_library_source.display(),
            custom_windows_source.display(),
            custom_windows_family_source.display()
        ),
        "Cargo target paths must resolve from their configuration"
    );

    let minimal_custom_target = write_minimal_custom_target_fixture(&root);
    let minimal_custom_target_sources = [
        "empty_abi.rs",
        "empty_environment.rs",
        "lib.rs",
        "no_os.rs",
        "unwind.rs",
        "vendor.rs",
    ]
    .map(|source| minimal_custom_target.join("src").join(source));
    assert_eq!(
        list_files(&install, &minimal_custom_target, &[]),
        minimal_custom_target_sources
            .iter()
            .map(|source| source.display().to_string())
            .collect::<Vec<_>>()
            .join("\n"),
        "valid custom target files must not require optional configuration fields"
    );

    let fuchsia_custom_target = write_fuchsia_custom_target_fixture(&root);
    let fuchsia_library_source = fuchsia_custom_target.join("src").join("lib.rs");
    let fuchsia_unix_source = fuchsia_custom_target.join("src").join("unix.rs");
    assert_eq!(
        list_files(&install, &fuchsia_custom_target, &[]),
        format!(
            "{}\n{}",
            fuchsia_library_source.display(),
            fuchsia_unix_source.display()
        ),
        "Fuchsia custom targets must select Unix sources"
    );

    let cargo_home = root.join("cargo-home");
    fs::create_dir_all(&cargo_home).expect("Cargo home directory must be created");
    fs::write(
        cargo_home.join("config.toml"),
        "[build]\ntarget = [\"x86_64-pc-windows-gnu\"]\n",
    )
    .expect("Cargo home configuration must be written");
    let cargo_home_target = write_target_fixture(&root, "cargo-home-target");
    fs::create_dir_all(cargo_home_target.join(".cargo"))
        .expect("local Cargo configuration directory must be created");
    fs::write(
        cargo_home_target.join(".cargo").join("config.toml"),
        "[build]\ntarget = [\"x86_64-unknown-linux-gnu\"]\n",
    )
    .expect("local Cargo configuration must be written");
    let cargo_home_unix_source = cargo_home_target.join("src").join("unix.rs");
    let cargo_home_windows_source = cargo_home_target.join("src").join("windows.rs");
    let from_cargo_home = list_files_with_cargo_home(&install, &cargo_home_target, &cargo_home);
    assert_eq!(
        from_cargo_home,
        format!(
            "{}\n{}\n{}",
            cargo_home_target.join("src").join("lib.rs").display(),
            cargo_home_unix_source.display(),
            cargo_home_windows_source.display()
        ),
        "Cargo target arrays from configuration files must merge"
    );

    let ignored_toml_fixture = write_extensionless_config_fixture(&root);
    let ignored_toml_library_source = ignored_toml_fixture.join("src").join("lib.rs");
    let ignored_toml_source = ignored_toml_fixture.join("src").join(if cfg!(windows) {
        "windows.rs"
    } else {
        "unix.rs"
    });
    let from_ignored_toml = list_files(&install, &ignored_toml_fixture, &[]);
    assert_eq!(
        from_ignored_toml,
        format!(
            "{}\n{}",
            ignored_toml_library_source.display(),
            ignored_toml_source.display()
        ),
        "an extensionless Cargo configuration must suppress config.toml"
    );
}

#[test]
fn installed_command_selects_git_merge_base_and_uncommitted_changes() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = git_mutation_fixture(&root, "merge-base", "main");
    let a = write_git_source(
        &fixture,
        "src/a.rs",
        "pub fn a() -> bool { let value = true; value }\n",
    );
    let b = write_git_source(
        &fixture,
        "src/b.rs",
        "pub fn b() -> bool { let value = true; value }\n",
    );
    let c = write_git_source(
        &fixture,
        "src/c.rs",
        "pub fn c() -> bool { let value = true; value }\n",
    );
    let d = write_git_source(
        &fixture,
        "src/d.rs",
        "pub fn d() -> bool { let value = true; value }\n",
    );
    commit_all(&fixture, "base");
    run_git(&fixture, &["switch", "-c", "feature"]);

    run_git(&fixture, &["switch", "main"]);
    write_git_source(
        &fixture,
        "src/b.rs",
        "pub fn b() -> bool { let value = false; value }\n",
    );
    commit_all(&fixture, "base moves ahead");
    run_git(&fixture, &["switch", "feature"]);

    write_git_source(
        &fixture,
        "src/c.rs",
        "pub fn c() -> bool { let value = false; value }\n",
    );
    commit_all(&fixture, "feature commit");
    write_git_source(
        &fixture,
        "src/d.rs",
        "pub fn d() -> bool { let value = false; value }\n",
    );
    run_git(&fixture, &["add", "src/d.rs"]);
    write_git_source(
        &fixture,
        "src/a.rs",
        "pub fn a() -> bool { let value = false; value }\n",
    );

    for source in [&a, &c, &d] {
        assert_dry_run_total(&git_dry_run(&install, &fixture, Some("main"), source), 1);
    }
    assert_dry_run_total(&git_dry_run(&install, &fixture, Some("main"), &b), 0);
}

#[test]
fn installed_command_uses_git_remote_default_and_local_branch_fallback() {
    let root = smoke_root();
    let install = install_command(&root);
    let remote = root.join("remote.git");
    let remote_text = remote.to_str().expect("remote path must be UTF-8");
    run_git(
        &root,
        &["init", "--bare", "--initial-branch=trunk", remote_text],
    );

    let seed = git_mutation_fixture(&root, "remote-seed", "trunk");
    write_git_source(
        &seed,
        "src/lib.rs",
        "pub fn value() -> bool { let value = true; value }\n",
    );
    commit_all(&seed, "seed");
    run_git(&seed, &["remote", "add", "origin", remote_text]);
    run_git(&seed, &["push", "--set-upstream", "origin", "trunk"]);

    let clone = root.join("remote-clone");
    let clone_text = clone.to_str().expect("clone path must be UTF-8");
    run_git(&root, &["clone", remote_text, clone_text]);
    run_git(&clone, &["switch", "-c", "feature"]);
    let remote_source = write_git_source(
        &clone,
        "src/lib.rs",
        "pub fn value() -> bool { let value = false; value }\n",
    );
    assert_dry_run_total(&git_dry_run(&install, &clone, None, &remote_source), 1);

    let fallback = git_mutation_fixture(&root, "master-fallback", "master");
    let fallback_source = write_git_source(
        &fallback,
        "src/lib.rs",
        "pub fn value() -> bool { let value = true; value }\n",
    );
    commit_all(&fallback, "base");
    run_git(&fallback, &["switch", "-c", "feature"]);
    write_git_source(
        &fallback,
        "src/lib.rs",
        "pub fn value() -> bool { let value = false; value }\n",
    );
    assert_dry_run_total(&git_dry_run(&install, &fallback, None, &fallback_source), 1);

    let main_only = git_mutation_fixture(&root, "main-only", "main");
    let main_source = write_git_source(
        &main_only,
        "src/lib.rs",
        "pub fn value() -> bool { let value = true; value }\n",
    );
    commit_all(&main_only, "base");
    run_git(&main_only, &["switch", "-c", "feature"]);
    write_git_source(
        &main_only,
        "src/lib.rs",
        "pub fn value() -> bool { let value = false; value }\n",
    );
    assert_dry_run_total(&git_dry_run(&install, &main_only, None, &main_source), 1);
}

#[test]
fn installed_command_selects_added_and_renamed_git_source_files() {
    let root = smoke_root();
    let install = install_command(&root);

    let added = git_mutation_fixture(&root, "added", "main");
    write_git_source(
        &added,
        "src/lib.rs",
        "pub fn base() -> bool { let value = true; value }\n",
    );
    commit_all(&added, "base");
    run_git(&added, &["switch", "-c", "feature"]);
    let added_source = write_git_source(
        &added,
        "src/added.rs",
        "pub fn added() -> bool { let value = true; value }\n",
    );
    run_git(&added, &["add", "src/added.rs"]);
    assert_dry_run_total(
        &git_dry_run(&install, &added, Some("main"), &added_source),
        1,
    );

    let renamed = git_mutation_fixture(&root, "renamed", "main");
    let old = write_git_source(
        &renamed,
        "src/old.rs",
        "pub fn changed() -> bool { let value = true; value }\npub fn one() -> bool { let value = true; value }\npub fn two() -> bool { let value = true; value }\npub fn three() -> bool { let value = true; value }\npub fn four() -> bool { let value = true; value }\n",
    );
    commit_all(&renamed, "base");
    run_git(&renamed, &["switch", "-c", "feature"]);
    let new = renamed.join("src/new.rs");
    run_git(
        &renamed,
        &[
            "mv",
            old.strip_prefix(&renamed)
                .expect("renamed source must be below the repository")
                .to_str()
                .expect("renamed source path must be UTF-8"),
            "src/new.rs",
        ],
    );
    assert_dry_run_total(&git_dry_run(&install, &renamed, Some("main"), &new), 0);
    fs::write(
        &new,
        "pub fn changed() -> bool { let value = false; value }\npub fn one() -> bool { let value = true; value }\npub fn two() -> bool { let value = true; value }\npub fn three() -> bool { let value = true; value }\npub fn four() -> bool { let value = true; value }\n",
    )
    .expect("renamed Git source must be written");
    run_git(&renamed, &["add", "src/new.rs"]);
    assert_dry_run_total(&git_dry_run(&install, &renamed, Some("main"), &new), 1);
}

#[test]
fn installed_command_ignores_deleted_git_lines_and_selects_multiple_hunks() {
    let root = smoke_root();
    let install = install_command(&root);

    let deleted = git_mutation_fixture(&root, "deleted", "main");
    let deleted_source = write_git_source(
        &deleted,
        "src/lib.rs",
        "pub fn deleted() -> bool { let value = true; value }\npub fn retained() -> bool { let value = true; value }\n",
    );
    commit_all(&deleted, "base");
    run_git(&deleted, &["switch", "-c", "feature"]);
    write_git_source(
        &deleted,
        "src/lib.rs",
        "pub fn retained() -> bool { let value = true; value }\n",
    );
    run_git(&deleted, &["add", "src/lib.rs"]);
    assert_dry_run_total(
        &git_dry_run(&install, &deleted, Some("main"), &deleted_source),
        0,
    );

    let hunks = git_mutation_fixture(&root, "hunks", "main");
    let hunk_source = write_git_source(
        &hunks,
        "src/lib.rs",
        "pub fn first() -> bool { let value = true; value }\npub fn keep_one() -> bool { let value = true; value }\npub fn keep_two() -> bool { let value = true; value }\npub fn keep_three() -> bool { let value = true; value }\npub fn second() -> bool { let value = true; value }\n",
    );
    commit_all(&hunks, "base");
    run_git(&hunks, &["switch", "-c", "feature"]);
    write_git_source(
        &hunks,
        "src/lib.rs",
        "pub fn first() -> bool { let value = false; value }\npub fn keep_one() -> bool { let value = true; value }\npub fn keep_two() -> bool { let value = true; value }\npub fn keep_three() -> bool { let value = true; value }\npub fn second() -> bool { let value = false; value }\n",
    );
    assert_dry_run_total(
        &git_dry_run(&install, &hunks, Some("main"), &hunk_source),
        2,
    );
}

#[test]
fn installed_command_succeeds_when_git_diff_has_no_mutable_lines() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = git_mutation_fixture(&root, "no-mutants", "main");
    let source = write_git_source(
        &fixture,
        "src/lib.rs",
        "pub fn value() -> bool { let value = true; value }\n",
    );
    commit_all(&fixture, "base");
    run_git(&fixture, &["switch", "-c", "feature"]);
    fs::write(fixture.join("README.md"), "Changed documentation.\n")
        .expect("Git fixture README must be written");
    commit_all(&fixture, "docs only");

    let output = git_dry_run(&install, &fixture, Some("main"), &source);
    assert_dry_run_total(&output, 0);
    assert_eq!(
        String::from_utf8(output.stdout)
            .expect("zero-mutant output must be UTF-8")
            .trim(),
        "Total: 0 mutation(s) would be generated. No files written, no tests run."
    );
}

#[test]
fn installed_command_succeeds_when_git_diff_contains_quoted_file_paths() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = git_mutation_fixture(&root, "quoted-paths", "main");
    let source = write_git_source(
        &fixture,
        "src/lib.rs",
        "pub fn first() -> bool { let value = true; value }\npub fn second() -> bool { let value = true; value }\n",
    );
    commit_all(&fixture, "base");
    run_git(&fixture, &["switch", "-c", "feature"]);
    write_git_source(
        &fixture,
        "src/lib.rs",
        "pub fn first() -> bool { let value = false; value }\npub fn second() -> bool { let value = true; value }\n",
    );
    fs::write(
        fixture.join("docs with\ttab.txt"),
        "Documentation with special tab path.\n",
    )
    .expect("Git fixture file with tab in name must be written");
    commit_all(&fixture, "quoted path docs and first function change");

    let output = git_dry_run(&install, &fixture, Some("main"), &source);
    assert_dry_run_total(&output, 1);
}

#[test]
fn installed_command_selects_git_lines_from_outside_the_repository() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = git_mutation_fixture(&root, "outside-cwd", "main");
    let source = write_git_source(
        &fixture,
        "src/lib.rs",
        "pub fn first() -> bool { let value = true; value }\npub fn second() -> bool { let value = true; value }\n",
    );
    commit_all(&fixture, "base");
    run_git(&fixture, &["switch", "-c", "feature"]);
    write_git_source(
        &fixture,
        "src/lib.rs",
        "pub fn first() -> bool { let value = false; value }\npub fn second() -> bool { let value = true; value }\n",
    );

    // Issue #139: the process working directory sits outside the Git
    // repository that contains the target. Selection must still work.
    let outside = std::env::temp_dir().join(format!("mutarust-outside-cwd-{}", std::process::id()));
    fs::create_dir_all(&outside).expect("outside working directory must be created");
    let output = Command::new(command_path(&install))
        .args(["--git-diff-lines", "--git-diff-base", "main", "--no-exec"])
        .arg(&source)
        .current_dir(&outside)
        .env("TMPDIR", &outside)
        .env("TEMP", &outside)
        .env("TMP", &outside)
        .output()
        .expect("installed mutarust must start from an outside working directory");
    assert!(
        output.status.success(),
        "changed-line selection must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("Generated: 1"),
        "changed-line selection must generate one mutant: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn installed_command_selects_changed_lines_that_start_with_plus_prefix() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = git_mutation_fixture(&root, "plus-prefix-lines", "main");
    let source = write_git_source(
        &fixture,
        "src/lib.rs",
        "pub fn value() -> bool { let value = true; value }\npub fn msg() -> &'static str {\n    \"score:\n++ bonus points\nend\"\n}\n",
    );
    commit_all(&fixture, "base");
    run_git(&fixture, &["switch", "-c", "feature"]);
    write_git_source(
        &fixture,
        "src/lib.rs",
        "pub fn value() -> bool { let value = false; value }\npub fn msg() -> &'static str {\n    \"score:\n++ extra points\nend\"\n}\n",
    );

    // The added source line `++ extra points` prints as `+++ extra points`
    // in the diff. Git prints that shape for file headers too, so the run
    // must read the hunk body, not a header, and keep selecting the change.
    let output = git_dry_run(&install, &fixture, Some("main"), &source);
    assert_dry_run_total(&output, 1);
}

#[test]
fn installed_command_selects_hunks_after_plus_prefix_header_like_content() {
    let root = smoke_root();
    let install = install_command(&root);
    let fixture = git_mutation_fixture(&root, "plus-prefix-header-like", "main");
    let source = write_git_source(
        &fixture,
        "src/lib.rs",
        "pub fn msg() -> &'static str {\n    \"list:\n++ b/src/other.rs\nend\"\n}\npub fn value() -> bool { let value = true; value }\n",
    );
    commit_all(&fixture, "base");
    run_git(&fixture, &["switch", "-c", "feature"]);
    write_git_source(
        &fixture,
        "src/lib.rs",
        "pub fn msg() -> &'static str {\n    \"list:\n++ b/src/changed.rs\nend\"\n}\npub fn value() -> bool { let value = false; value }\n",
    );

    // The added source line `++ b/src/changed.rs` prints as
    // `+++ b/src/changed.rs`. That shape names a file header, so the run
    // must keep the later hunk on src/lib.rs and mutate the bool change.
    let output = git_dry_run(&install, &fixture, Some("main"), &source);
    assert_dry_run_total(&output, 1);
}

#[test]
fn installed_command_validates_git_scope_and_base_controls() {
    let root = smoke_root();
    let install = install_command(&root);
    let non_git = root.join("non-git");
    let non_git_source = non_git.join("src/lib.rs");
    fs::create_dir_all(
        non_git_source
            .parent()
            .expect("non-Git source must have a parent"),
    )
    .expect("non-Git source directory must be created");
    fs::write(
        non_git.join("Cargo.toml"),
        "[package]\nname = \"non-git\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("non-Git manifest must be written");
    fs::write(&non_git_source, "pub fn value() -> bool { true }\n")
        .expect("non-Git source must be written");
    assert_git_scope_error(
        git_dry_run(&install, &non_git, None, &non_git_source),
        "could not find a Git repository",
    );

    let fixture = git_mutation_fixture(&root, "bad-base", "main");
    let source = write_git_source(&fixture, "src/lib.rs", "pub fn value() -> bool { true }\n");
    commit_all(&fixture, "base");
    assert_git_scope_error(
        git_dry_run(&install, &fixture, Some("does-not-exist"), &source),
        "does-not-exist",
    );

    let output = Command::new(command_path(&install))
        .args(["--git-diff-base", "main", "--dry-run"])
        .arg(&source)
        .current_dir(&fixture)
        .output()
        .expect("installed mutarust must reject a base without changed-line selection");
    assert_eq!(output.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("--git-diff-base requires --git-diff-lines"),
        "invalid Git controls must explain the required selector"
    );
}

fn install_command(_root: &Path) -> PathBuf {
    INSTALL_CLEANUP_REGISTERED.get_or_init(|| {
        let registered = unsafe { libc::atexit(clean_installed_command) };
        assert_eq!(registered, 0, "installed command cleanup must register");
    });
    INSTALLED_COMMAND
        .get_or_init(|| {
            let root = installed_command_root();
            let package_target = root.join("package-target");
            let target = root.join("target");
            let install = root.join("install");
            let package = package_crate(&package_target);
            let install_status = Command::new(env!("CARGO"))
                .args(["install", "--path"])
                .arg(package)
                .arg("--root")
                .arg(&install)
                .args(["--locked", "--force"])
                .env("CARGO_TARGET_DIR", target)
                .status()
                .expect("cargo install must start");
            assert!(install_status.success(), "cargo install must succeed");
            install
        })
        .clone()
}

extern "C" fn clean_installed_command() {
    let _ = fs::remove_dir_all(installed_command_root());
}

fn installed_command_root() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("installed-command-{}", std::process::id()))
}

fn run_git(directory: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .output()
        .expect("Git command must start");
    assert!(
        output.status.success(),
        "Git command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_mutation_fixture(root: &Path, name: &str, branch: &str) -> PathBuf {
    let fixture = root.join(name);
    fs::create_dir_all(fixture.join("src")).expect("Git fixture source directory must be created");
    fs::write(fixture.join("src/lib.rs"), "").expect("Git fixture library source must be written");
    fs::write(
        fixture.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    )
    .expect("Git fixture manifest must be written");
    run_git(&fixture, &["init", "--initial-branch", branch]);
    run_git(
        &fixture,
        &["config", "user.email", "mutarust@example.invalid"],
    );
    run_git(&fixture, &["config", "user.name", "Mutarust Test"]);
    fixture
}

fn write_git_source(repository: &Path, relative: &str, text: &str) -> PathBuf {
    let source = repository.join(relative);
    fs::create_dir_all(source.parent().expect("Git source must have a parent"))
        .expect("Git source directory must be created");
    fs::write(&source, text).expect("Git source must be written");
    source
}

fn commit_all(repository: &Path, message: &str) {
    run_git(repository, &["add", "."]);
    run_git(repository, &["commit", "--message", message]);
}

fn git_dry_run(
    install: &Path,
    repository: &Path,
    base: Option<&str>,
    source: &Path,
) -> std::process::Output {
    let mut command = Command::new(command_path(install));
    command.args(["--git-diff-lines", "--dry-run"]);
    if let Some(base) = base {
        command.args(["--git-diff-base", base]);
    }
    command
        .arg(source)
        .current_dir(repository)
        .output()
        .expect("installed mutarust must select changed Git lines")
}

fn assert_dry_run_total(output: &std::process::Output, expected: usize) {
    assert!(
        output.status.success(),
        "changed-line selection must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("Total: {expected} mutation(s) would be generated")),
        "changed-line selection must report {expected} mutants: {stdout}"
    );
}

fn assert_git_scope_error(output: std::process::Output, required_text: &str) {
    assert_eq!(
        output.status.code(),
        Some(3),
        "Git scope errors must return exit value 3"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(required_text),
        "Git scope error must identify {required_text}"
    );
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("Total:"),
        "Git scope errors must not select an unfiltered source scope"
    );
}

fn git_status(directory: &Path) -> String {
    let output = Command::new("git")
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .current_dir(directory)
        .output()
        .expect("Git status must start");
    assert!(output.status.success(), "Git status must succeed");
    String::from_utf8(output.stdout).expect("Git status must be UTF-8")
}

fn stable_mutant_ids(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("  ID: "))
        .map(str::to_owned)
        .collect()
}

#[cfg(unix)]
fn mutarust_temp_entries(directory: &Path) -> Vec<PathBuf> {
    fs::read_dir(directory)
        .expect("mutation temporary root must be readable")
        .map(|entry| entry.expect("temporary entry must be readable").path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("mutarust-"))
        })
        .collect()
}

fn write_explicit_test_package(fixture: &Path) -> PathBuf {
    let package = fixture.join("tests").join("fixture-crate");
    fs::create_dir_all(package.join("src"))
        .expect("explicit test package source directory must be created");
    fs::create_dir_all(package.join("tests"))
        .expect("explicit test package test directory must be created");
    fs::write(
        package.join("Cargo.toml"),
        "[package]\nname = \"fixture-crate\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("explicit test package manifest must be written");
    fs::write(package.join("src").join("lib.rs"), "pub fn fixture() {}\n")
        .expect("explicit test package library must be written");
    fs::write(
        package.join("tests").join("integration.rs"),
        "#[test] fn test() {}\n",
    )
    .expect("explicit test package integration test must be written");

    package
}

fn write_mutation_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("mutation-fixture");
    fs::create_dir_all(fixture.join("checked").join("src"))
        .expect("checked mutation fixture source must be created");
    fs::create_dir_all(fixture.join("checked").join("tests"))
        .expect("checked mutation fixture tests must be created");
    fs::create_dir_all(fixture.join("other").join("src"))
        .expect("other mutation fixture source must be created");
    fs::create_dir_all(fixture.join("other").join("tests"))
        .expect("other mutation fixture tests must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        "[workspace]\nmembers = [\"checked\", \"other\"]\nresolver = \"2\"\n",
    )
    .expect("mutation fixture manifest must be written");
    fs::write(
        fixture.join("checked").join("Cargo.toml"),
        "[package]\nname = \"mutation-checked\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("checked mutation fixture manifest must be written");
    fs::write(
        fixture.join("checked").join("src").join("lib.rs"),
        "pub fn checked() -> bool { let value = true; value }\npub fn unchecked() -> bool { let value = true; value }\n",
    )
    .expect("mutation fixture source must be written");
    fs::write(
        fixture.join("checked").join("tests").join("mutation.rs"),
        "#[test]\nfn detects_checked_value() {\n    assert!(mutation_checked::checked());\n}\n",
    )
    .expect("mutation fixture test must be written");
    fs::write(
        fixture.join("other").join("Cargo.toml"),
        "[package]\nname = \"mutation-other\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("other mutation fixture manifest must be written");
    fs::write(
        fixture.join("other").join("src").join("lib.rs"),
        "pub fn value() {}\n",
    )
    .expect("other mutation fixture source must be written");
    fs::write(
        fixture.join("other").join("tests").join("failing.rs"),
        "#[test]\nfn is_unrelated_and_failing() {\n    assert!(false);\n}\n",
    )
    .expect("other mutation fixture test must be written");
    fixture
}

fn write_expression_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("expression-fixture");
    fs::create_dir_all(fixture.join("src"))
        .expect("expression fixture source directory must be created");
    fs::create_dir_all(fixture.join("tests"))
        .expect("expression fixture test directory must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        include_str!("fixtures/expression/Cargo.toml"),
    )
    .expect("expression fixture manifest must be written");
    fs::write(
        fixture.join("src").join("lib.rs"),
        include_str!("fixtures/expression/src/lib.rs"),
    )
    .expect("expression fixture source must be written");
    fs::write(
        fixture.join("tests").join("expression.rs"),
        include_str!("fixtures/expression/tests/expression.rs"),
    )
    .expect("expression fixture tests must be written");
    fs::write(
        fixture.join("expected-mutants.txt"),
        include_str!("fixtures/expression/expected-mutants.txt"),
    )
    .expect("expected expression mutants must be written");
    fixture
}

fn write_value_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("value-fixture");
    fs::create_dir_all(fixture.join("src"))
        .expect("value fixture source directory must be created");
    fs::create_dir_all(fixture.join("tests"))
        .expect("value fixture test directory must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        include_str!("fixtures/value/Cargo.toml"),
    )
    .expect("value fixture manifest must be written");
    fs::write(
        fixture.join("src").join("lib.rs"),
        include_str!("fixtures/value/src/lib.rs"),
    )
    .expect("value fixture source must be written");
    fs::write(
        fixture.join("tests").join("value.rs"),
        include_str!("fixtures/value/tests/value.rs"),
    )
    .expect("value fixture tests must be written");
    fs::write(
        fixture.join("expected-mutants.txt"),
        include_str!("fixtures/value/expected-mutants.txt"),
    )
    .expect("expected value mutants must be written");
    fixture
}

fn write_concurrency_selection_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("concurrency-selection-fixture");
    fs::create_dir_all(fixture.join("src"))
        .expect("concurrency fixture source directory must be created");
    fs::create_dir_all(fixture.join("tests"))
        .expect("concurrency fixture test directory must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        include_str!("fixtures/concurrency-selection/Cargo.toml"),
    )
    .expect("concurrency fixture manifest must be written");
    fs::write(
        fixture.join("src").join("lib.rs"),
        include_str!("fixtures/concurrency-selection/src/lib.rs"),
    )
    .expect("concurrency fixture source must be written");
    fs::write(
        fixture.join("tests").join("concurrency_selection.rs"),
        include_str!("fixtures/concurrency-selection/tests/concurrency_selection.rs"),
    )
    .expect("concurrency fixture tests must be written");
    fs::write(
        fixture.join("expected-mutants.txt"),
        include_str!("fixtures/concurrency-selection/expected-mutants.txt"),
    )
    .expect("expected concurrency mutants must be written");
    fixture
}

fn write_error_panic_cleanup_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("error-panic-cleanup-fixture");
    fs::create_dir_all(fixture.join("src"))
        .expect("error fixture source directory must be created");
    fs::create_dir_all(fixture.join("tests"))
        .expect("error fixture test directory must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        include_str!("fixtures/error-panic-cleanup/Cargo.toml"),
    )
    .expect("error fixture manifest must be written");
    fs::write(
        fixture.join("src").join("lib.rs"),
        include_str!("fixtures/error-panic-cleanup/src/lib.rs"),
    )
    .expect("error fixture source must be written");
    fs::write(
        fixture.join("tests").join("error_panic_cleanup.rs"),
        include_str!("fixtures/error-panic-cleanup/tests/error_panic_cleanup.rs"),
    )
    .expect("error fixture tests must be written");
    fs::write(
        fixture.join("expected-mutants.txt"),
        include_str!("fixtures/error-panic-cleanup/expected-mutants.txt"),
    )
    .expect("expected error mutants must be written");
    fixture
}

fn write_control_flow_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("control-flow-fixture");
    fs::create_dir_all(fixture.join("src"))
        .expect("control-flow fixture source directory must be created");
    fs::create_dir_all(fixture.join("tests"))
        .expect("control-flow fixture test directory must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        include_str!("fixtures/control-flow/Cargo.toml"),
    )
    .expect("control-flow fixture manifest must be written");
    fs::write(
        fixture.join("src").join("lib.rs"),
        include_str!("fixtures/control-flow/src/lib.rs"),
    )
    .expect("control-flow fixture source must be written");
    fs::write(
        fixture.join("tests").join("control_flow.rs"),
        include_str!("fixtures/control-flow/tests/control_flow.rs"),
    )
    .expect("control-flow fixture tests must be written");
    fs::write(
        fixture.join("expected-mutants.txt"),
        include_str!("fixtures/control-flow/expected-mutants.txt"),
    )
    .expect("expected control-flow mutants must be written");
    fixture
}

fn write_coverage_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("coverage-fixture");
    let package = fixture.join("checked");
    fs::create_dir_all(package.join("src"))
        .expect("coverage fixture source directory must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        "[workspace]\nmembers = [\"checked\"]\nresolver = \"2\"\n",
    )
    .expect("coverage fixture workspace manifest must be written");
    fs::write(
        package.join("Cargo.toml"),
        "[package]\nname = \"coverage-checked\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("coverage fixture package manifest must be written");
    fs::write(
        package.join("src").join("lib.rs"),
        "pub fn detected() -> bool { let value = true; value }\npub fn escaped() -> bool { let value = true; value }\npub fn uncovered() -> bool { let value = true; value }\n",
    )
    .expect("coverage fixture source must be written");
    fixture
}

fn write_shared_coverage_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("shared-coverage-fixture");
    let package = fixture.join("checked");
    fs::create_dir_all(package.join("src"))
        .expect("shared coverage fixture source directory must be created");
    fs::create_dir_all(package.join("tests"))
        .expect("shared coverage fixture test directory must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        "[workspace]\nmembers = [\"checked\"]\nresolver = \"2\"\n",
    )
    .expect("shared coverage fixture workspace manifest must be written");
    fs::write(
        package.join("Cargo.toml"),
        "[package]\nname = \"shared-coverage-checked\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("shared coverage fixture package manifest must be written");
    fs::write(
        package.join("src").join("lib.rs"),
        "pub fn first() -> bool { let value = true; value }\npub fn second() -> bool { let value = true; value }\npub fn shared() -> bool { let value = true; value }\n",
    )
    .expect("shared coverage fixture source must be written");
    fs::write(
        package.join("tests").join("left.rs"),
        "#[test]\nfn shared() {}\n",
    )
    .expect("shared coverage left test must be written");
    fs::write(
        package.join("tests").join("right.rs"),
        "#[test]\nfn shared() {}\n",
    )
    .expect("shared coverage right test must be written");
    fixture
}

fn write_external_mutation_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("external-mutation-fixture");
    let project = fixture.join("project");
    let application = project.join("application");
    let external = fixture.join("external");
    let support = fixture.join("support");
    fs::create_dir_all(application.join("tests")).expect("external fixture tests must be created");
    fs::create_dir_all(&external).expect("external fixture source must be created");
    fs::create_dir_all(support.join("src")).expect("local dependency source must be created");
    fs::create_dir_all(fixture.join(".cargo"))
        .expect("ancestor Cargo configuration must be created");
    fs::write(
        project.join("Cargo.toml"),
        "[workspace]\nmembers = [\"application\"]\nresolver = \"2\"\n",
    )
    .expect("external fixture workspace manifest must be written");
    fs::write(
        application.join("Cargo.toml"),
        "[package]\nname = \"external-mutation-application\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[package.metadata]\nreport_dir = \"/tmp/mutarust-user-report\"\n\n[package.metadata.tool.dependencies]\npath = \"/tmp/mutarust-user-report\"\n\n[lib]\npath = \"../../external/lib.rs\"\n\n[dependencies]\nlocal-support = { path = \"../../support\" }\n",
    )
    .expect("external fixture package manifest must be written");
    fs::write(
        external.join("lib.rs"),
        "pub fn checked() -> bool { let value = true; value }\npub fn unchecked() -> bool { let value = true; value }\npub fn configured() -> bool { cfg!(config_check) }\npub fn local_value() -> u8 { local_support::value() }\n",
    )
    .expect("external fixture source must be written");
    fs::write(
        application.join("tests").join("mutation.rs"),
        "#[test]\nfn detects_required_values() {\n    assert!(external_mutation_application::checked());\n    assert!(external_mutation_application::configured());\n    assert_eq!(external_mutation_application::local_value(), 7);\n}\n",
    )
    .expect("external fixture test must be written");
    fs::write(
        support.join("Cargo.toml"),
        "[package]\nname = \"local-support\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("local dependency manifest must be written");
    fs::write(
        support.join("src").join("lib.rs"),
        "pub fn value() -> u8 { 7 }\n",
    )
    .expect("local dependency source must be written");
    fs::write(
        fixture.join(".cargo").join("config.toml"),
        "[build]\nrustflags = [\"--cfg\", \"config_check\"]\n",
    )
    .expect("ancestor Cargo configuration must be written");
    fixture
}

fn write_fixture(root: &Path) -> PathBuf {
    let fixture = root.join("fixture");
    fs::create_dir_all(fixture.join("src")).expect("fixture source directory must be created");
    fs::create_dir_all(fixture.join("src").join("nested"))
        .expect("fixture nested source directory must be created");
    fs::create_dir_all(fixture.join("src").join("shared_tests"))
        .expect("fixture inline test module directory must be created");
    fs::create_dir_all(fixture.join("tests")).expect("fixture test directory must be created");
    fs::create_dir_all(fixture.join("tests").join("support"))
        .expect("fixture nested test directory must be created");
    fs::create_dir_all(fixture.join("examples"))
        .expect("fixture example directory must be created");
    fs::create_dir_all(fixture.join("fixtures")).expect("fixture data directory must be created");
    fs::create_dir_all(fixture.join("vendor")).expect("fixture vendor directory must be created");
    fs::create_dir_all(fixture.join("vendor").join("crate").join("tests"))
        .expect("fixture nested vendor test directory must be created");
    fs::create_dir_all(fixture.join("generated"))
        .expect("fixture generated directory must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("fixture manifest must be written");
    fs::write(
        fixture.join("src").join("lib.rs"),
        "mod math;\n#[cfg(test)] mod tests { include!(\"test_support.rs\"); }\n#[cfg(test)] mod shared_tests { #[path = \"../math.rs\"] mod shared_math; }\n#[cfg(test)] mod external_tests;\n#[cfg_attr(test, path = \"cfg_attr_test_support.rs\")] mod cfg_attr_switch;\n#[cfg(not(not(test)))] mod double_test_support;\n",
    )
    .expect("fixture library must be written");
    fs::write(fixture.join("src").join("math.rs"), "pub fn add() {}\n")
        .expect("fixture source must be written");
    fs::write(
        fixture.join("src").join(".hidden.rs"),
        "pub fn hidden() {}\n",
    )
    .expect("fixture hidden source must be written");
    fs::write(
        fixture.join("src").join("nested").join("inside.rs"),
        "pub fn inside() {}\n",
    )
    .expect("fixture nested source must be written");
    fs::write(
        fixture.join("src").join("math_test.rs"),
        "#[test] fn test() {}\n",
    )
    .expect("fixture unit test must be written");
    fs::write(
        fixture.join("src").join("test_support.rs"),
        "pub fn test_support() {}\n",
    )
    .expect("fixture test support must be written");
    fs::write(
        fixture.join("src").join("external_tests.rs"),
        "#[path = \"external_test_support.rs\"] mod support;\n",
    )
    .expect("fixture external test module must be written");
    fs::write(
        fixture.join("src").join("external_test_support.rs"),
        "pub fn external_test_support() {}\n",
    )
    .expect("fixture external test support must be written");
    fs::write(
        fixture.join("src").join("cfg_attr_test_support.rs"),
        "pub fn cfg_attr_test_support() {}\n",
    )
    .expect("fixture cfg_attr test support must be written");
    fs::write(
        fixture.join("src").join("double_test_support.rs"),
        "pub fn double_test_support() {}\n",
    )
    .expect("fixture double test support must be written");
    fs::write(
        fixture.join("tests").join("example_test.rs"),
        "#[test] fn test() {}\n",
    )
    .expect("fixture test helper must be written");
    fs::write(
        fixture.join("tests").join("support").join("nested_test.rs"),
        "#[test] fn test() {}\n",
    )
    .expect("fixture nested test helper must be written");
    fs::write(
        fixture.join("tests").join("integration.rs"),
        "#[test] fn test() {}\n",
    )
    .expect("fixture integration test must be written");
    fs::write(fixture.join("examples").join("demo.rs"), "fn main() {}\n")
        .expect("fixture example must be written");
    fs::write(fixture.join("fixtures").join("input.rs"), "fn input() {}\n")
        .expect("fixture data must be written");
    fs::write(
        fixture.join("vendor").join("dependency.rs"),
        "fn dep() {}\n",
    )
    .expect("fixture dependency must be written");
    fs::write(
        fixture
            .join("vendor")
            .join("crate")
            .join("tests")
            .join("case.rs"),
        "#[test] fn test() {}\n",
    )
    .expect("fixture vendor test must be written");
    fs::write(
        fixture.join("generated").join("output.rs"),
        "fn output() {}\n",
    )
    .expect("fixture generated source must be written");
    fs::canonicalize(fixture).expect("fixture path must resolve")
}

fn write_configured_target_fixture(root: &Path) -> PathBuf {
    let fixture = write_target_fixture(root, "configured-target");
    fs::create_dir_all(fixture.join(".cargo")).expect("target configuration directory must exist");
    fs::write(
        fixture.join(".cargo").join("config.toml"),
        "[build]\ntarget = \"x86_64-pc-windows-gnu\"\n",
    )
    .expect("Cargo target configuration must be written");
    fixture
}

fn write_target_precedence_fixture(root: &Path) -> PathBuf {
    let fixture = write_target_fixture(root, "target-precedence");
    let configuration_directory = fixture.join(".cargo");
    fs::create_dir_all(&configuration_directory)
        .expect("target configuration directory must be created");
    fs::write(
        configuration_directory.join("config"),
        "[build]\ntarget = \"x86_64-pc-windows-gnu\"\n",
    )
    .expect("extensionless Cargo configuration must be written");
    fs::write(
        configuration_directory.join("config.toml"),
        "[build]\ntarget = \"x86_64-unknown-linux-gnu\"\n",
    )
    .expect("TOML Cargo configuration must be written");
    fixture
}

fn write_target_array_fixture(root: &Path) -> PathBuf {
    let fixture = write_target_fixture(root, "target-array");
    let configuration_directory = fixture.join(".cargo");
    fs::create_dir_all(&configuration_directory)
        .expect("target configuration directory must be created");
    fs::write(
        configuration_directory.join("config.toml"),
        "[build]\ntarget = [\"x86_64-pc-windows-gnu\", \"x86_64-unknown-linux-gnu\"]\n",
    )
    .expect("Cargo target array configuration must be written");
    fs::write(
        fixture.join("src").join("lib.rs"),
        "#[cfg(windows)] mod windows;\n#[cfg(unix)] mod unix;\n#[cfg_attr(windows, path = \"windows_path.rs\")]\n#[cfg_attr(unix, path = \"unix_path.rs\")]\nmod platform;\n#[cfg_attr(windows, path = \"windows_fallback_path.rs\")]\nmod fallback_platform;\n#[cfg(windows)]\n#[cfg_attr(unix, path = \"unix_impossible.rs\")]\nmod windows_default;\n#[cfg(windows)] mod windows_parent;\n",
    )
    .expect("target array library source must be written");
    fs::write(
        fixture.join("src").join("windows_path.rs"),
        "pub fn windows_path() {}\n",
    )
    .expect("Windows path source must be written");
    fs::write(
        fixture.join("src").join("unix_path.rs"),
        "pub fn unix_path() {}\n",
    )
    .expect("Unix path source must be written");
    fs::write(
        fixture.join("src").join("fallback_platform.rs"),
        "pub fn fallback_platform() {}\n",
    )
    .expect("fallback path source must be written");
    fs::write(
        fixture.join("src").join("windows_fallback_path.rs"),
        "pub fn windows_fallback_path() {}\n",
    )
    .expect("Windows fallback path source must be written");
    fs::write(
        fixture.join("src").join("windows_default.rs"),
        "pub fn windows_default() {}\n",
    )
    .expect("Windows default source must be written");
    fs::write(
        fixture.join("src").join("unix_impossible.rs"),
        "pub fn unix_impossible() {}\n",
    )
    .expect("impossible Unix path source must be written");
    fs::write(
        fixture.join("src").join("windows_parent.rs"),
        "#[cfg(unix)] mod unavailable_child;\npub fn windows_parent() {}\n",
    )
    .expect("Windows parent source must be written");
    fs::write(
        fixture.join("src").join("unavailable_child.rs"),
        "pub fn unavailable_child() {}\n",
    )
    .expect("unavailable child source must be written");
    fixture
}

fn write_host_tuple_target_fixture(root: &Path) -> PathBuf {
    let fixture = write_target_fixture(root, "host-tuple-target");
    let configuration_directory = fixture.join(".cargo");
    fs::create_dir_all(&configuration_directory)
        .expect("target configuration directory must be created");
    fs::write(
        configuration_directory.join("config.toml"),
        "[build]\ntarget = [\"host-tuple\", \"x86_64-pc-windows-gnu\"]\n",
    )
    .expect("host tuple Cargo configuration must be written");
    fixture
}

fn write_included_target_fixture(root: &Path) -> PathBuf {
    let fixture = write_target_fixture(root, "included-target");
    let configuration_directory = fixture.join(".cargo");
    fs::create_dir_all(&configuration_directory)
        .expect("target configuration directory must be created");
    fs::write(
        configuration_directory.join("config.toml"),
        "include = [\"targets.toml\"]\n",
    )
    .expect("Cargo include configuration must be written");
    fs::write(
        configuration_directory.join("targets.toml"),
        "[build]\ntarget = \"x86_64-pc-windows-gnu\"\n",
    )
    .expect("included Cargo target must be written");
    fixture
}

fn write_diamond_include_fixture(root: &Path) -> PathBuf {
    let fixture = write_target_fixture(root, "diamond-include");
    let configuration_directory = fixture.join(".cargo");
    fs::create_dir_all(&configuration_directory)
        .expect("target configuration directory must be created");
    fs::write(
        configuration_directory.join("config.toml"),
        "include = [\"first.toml\", \"second.toml\"]\n",
    )
    .expect("root Cargo configuration must be written");
    fs::write(
        configuration_directory.join("first.toml"),
        "include = [\"shared.toml\"]\n",
    )
    .expect("first Cargo configuration must be written");
    fs::write(
        configuration_directory.join("second.toml"),
        "include = [\"shared.toml\"]\n",
    )
    .expect("second Cargo configuration must be written");
    fs::write(
        configuration_directory.join("shared.toml"),
        "[build]\ntarget = \"x86_64-pc-windows-gnu\"\n",
    )
    .expect("shared Cargo configuration must be written");
    fixture
}

fn write_ancestor_custom_target_fixture(root: &Path) -> PathBuf {
    let fixture_root = root.join("custom-target-config");
    let fixture = fixture_root.join("project");
    let configuration_directory = fixture_root.join(".cargo");
    fs::create_dir_all(fixture.join("src"))
        .expect("custom target source directory must be created");
    fs::create_dir_all(fixture_root.join("targets"))
        .expect("custom target specification directory must be created");
    fs::create_dir_all(&configuration_directory)
        .expect("target configuration directory must be created");
    fs::write(
        configuration_directory.join("config.toml"),
        "[build]\ntarget = \"targets/windows.json\"\n",
    )
    .expect("custom target Cargo configuration must be written");
    fs::write(
        fixture_root.join("targets").join("windows.json"),
        "{\"llvm-target\":\"x86_64-pc-windows-gnu\",\"data-layout\":\"e-m:w-p270:32:32-p271:32:32-p272:64:64-i64:64-f80:128-n8:16:32:64-S128\",\"arch\":\"x86_64\",\"target-endian\":\"little\",\"target-pointer-width\":\"64\",\"target-c-int-width\":\"32\",\"max-atomic-width\":64,\"os\":\"windows\",\"env\":\"gnu\",\"vendor\":\"pc\",\"linker-flavor\":\"gnu\",\"executables\":true}\n",
    )
    .expect("custom target specification must be written");
    fs::write(
        fixture.join("Cargo.toml"),
        "[package]\nname = \"custom-target\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("custom target manifest must be written");
    fs::write(
        fixture.join("src").join("lib.rs"),
        "#[cfg(windows)] mod windows;\n#[cfg(target_family = \"windows\")] mod windows_family;\n#[cfg(target_has_atomic = \"64\")] mod atomic;\n#[cfg(unix)] mod unix;\n",
    )
    .expect("custom target library source must be written");
    fs::write(
        fixture.join("src").join("windows.rs"),
        "pub fn windows() {}\n",
    )
    .expect("custom target Windows source must be written");
    fs::write(
        fixture.join("src").join("windows_family.rs"),
        "pub fn windows_family() {}\n",
    )
    .expect("custom target family source must be written");
    fs::write(
        fixture.join("src").join("atomic.rs"),
        "pub fn atomic() {}\n",
    )
    .expect("custom target atomic source must be written");
    fs::write(fixture.join("src").join("unix.rs"), "pub fn unix() {}\n")
        .expect("custom target Unix source must be written");
    fs::canonicalize(fixture).expect("custom target fixture must resolve")
}

fn write_minimal_custom_target_fixture(root: &Path) -> PathBuf {
    let fixture_root = root.join("minimal-custom-target-config");
    let fixture = fixture_root.join("project");
    fs::create_dir_all(fixture.join("src"))
        .expect("minimal custom target source directory must be created");
    fs::create_dir_all(fixture_root.join(".cargo"))
        .expect("minimal custom target configuration directory must be created");
    fs::write(
        fixture_root.join(".cargo").join("config.toml"),
        "[build]\ntarget = \"thumb.json\"\n",
    )
    .expect("minimal custom target Cargo configuration must be written");
    fs::write(
        fixture_root.join("thumb.json"),
        "{\"llvm-target\":\"thumbv6-none-eabi\",\"data-layout\":\"e-m:e-p:32:32-Fi8-i64:64-v128:64:128-a:0:32-n32-S64\",\"arch\":\"arm\",\"target-pointer-width\":32}\n",
    )
    .expect("minimal custom target specification must be written");
    fs::write(
        fixture.join("Cargo.toml"),
        "[package]\nname = \"minimal-custom-target\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("minimal custom target manifest must be written");
    fs::write(
        fixture.join("src").join("lib.rs"),
        "#[cfg(target_os = \"none\")] mod no_os;\n#[cfg(target_vendor = \"unknown\")] mod vendor;\n#[cfg(target_env = \"\")] mod empty_environment;\n#[cfg(target_abi = \"\")] mod empty_abi;\n#[cfg(panic = \"unwind\")] mod unwind;\n",
    )
        .expect("minimal custom target library must be written");
    for source in [
        "no_os",
        "vendor",
        "empty_environment",
        "empty_abi",
        "unwind",
    ] {
        fs::write(
            fixture.join("src").join(format!("{source}.rs")),
            "pub fn source() {}\n",
        )
        .expect("minimal custom target conditional source must be written");
    }
    fs::canonicalize(fixture).expect("minimal custom target fixture must resolve")
}

fn write_fuchsia_custom_target_fixture(root: &Path) -> PathBuf {
    let fixture_root = root.join("fuchsia-custom-target-config");
    let fixture = fixture_root.join("project");
    fs::create_dir_all(fixture.join("src"))
        .expect("Fuchsia custom target source directory must be created");
    fs::create_dir_all(fixture_root.join(".cargo"))
        .expect("Fuchsia custom target configuration directory must be created");
    fs::write(
        fixture_root.join(".cargo").join("config.toml"),
        "[build]\ntarget = \"fuchsia.json\"\n",
    )
    .expect("Fuchsia custom target Cargo configuration must be written");
    fs::write(
        fixture_root.join("fuchsia.json"),
        "{\"llvm-target\":\"x86_64-unknown-fuchsia\",\"data-layout\":\"e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-f80:128-n8:16:32:64-S128\",\"arch\":\"x86_64\",\"target-endian\":\"little\",\"target-pointer-width\":64,\"os\":\"fuchsia\"}\n",
    )
    .expect("Fuchsia custom target specification must be written");
    fs::write(
        fixture.join("Cargo.toml"),
        "[package]\nname = \"fuchsia-custom-target\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("Fuchsia custom target manifest must be written");
    fs::write(
        fixture.join("src").join("lib.rs"),
        "#[cfg(unix)] mod unix;\n",
    )
    .expect("Fuchsia custom target library must be written");
    fs::write(fixture.join("src").join("unix.rs"), "pub fn unix() {}\n")
        .expect("Fuchsia custom target Unix source must be written");
    fs::canonicalize(fixture).expect("Fuchsia custom target fixture must resolve")
}

fn write_invalid_include_fixture(root: &Path) -> PathBuf {
    let fixture = write_target_fixture(root, "invalid-include");
    let configuration_directory = fixture.join(".cargo");
    fs::create_dir_all(&configuration_directory)
        .expect("target configuration directory must be created");
    fs::write(
        configuration_directory.join("config.toml"),
        "include = [\"targets.json\"]\n",
    )
    .expect("invalid Cargo include configuration must be written");
    fs::write(
        configuration_directory.join("targets.json"),
        "[build]\ntarget = \"x86_64-pc-windows-gnu\"\n",
    )
    .expect("invalid Cargo include target must be written");
    fixture
}

fn write_missing_include_fixture(root: &Path, optional: bool) -> PathBuf {
    let name = if optional {
        "optional-include"
    } else {
        "missing-include"
    };
    let fixture = write_target_fixture(root, name);
    let configuration_directory = fixture.join(".cargo");
    fs::create_dir_all(&configuration_directory)
        .expect("target configuration directory must be created");
    let include = if optional {
        "{ path = \"missing.toml\", optional = true }"
    } else {
        "\"missing.toml\""
    };
    fs::write(
        configuration_directory.join("config.toml"),
        format!("include = [{include}]\n"),
    )
    .expect("missing Cargo include configuration must be written");
    fixture
}

fn write_optional_directory_include_fixture(root: &Path) -> PathBuf {
    let fixture = write_target_fixture(root, "optional-directory-include");
    let configuration_directory = fixture.join(".cargo");
    fs::create_dir_all(configuration_directory.join("directory.toml"))
        .expect("optional Cargo include directory must be created");
    fs::write(
        configuration_directory.join("config.toml"),
        "include = [{ path = \"directory.toml\", optional = true }]\n",
    )
    .expect("optional Cargo include configuration must be written");
    fixture
}

fn write_target_configuration_fixture(root: &Path, name: &str, target: &str) -> PathBuf {
    let fixture = write_target_fixture(root, name);
    let configuration_directory = fixture.join(".cargo");
    fs::create_dir_all(&configuration_directory)
        .expect("target configuration directory must be created");
    fs::write(
        configuration_directory.join("config.toml"),
        format!("[build]\ntarget = \"{target}\"\n"),
    )
    .expect("Cargo target configuration must be written");
    fixture
}

fn write_target_type_conflict_fixture(root: &Path) -> PathBuf {
    let parent = root.join("target-type-conflict");
    let fixture = write_target_fixture(&parent, "project");
    fs::create_dir_all(parent.join(".cargo"))
        .expect("ancestor target configuration directory must be created");
    fs::create_dir_all(fixture.join(".cargo"))
        .expect("project target configuration directory must be created");
    fs::write(
        parent.join(".cargo").join("config.toml"),
        "[build]\ntarget = \"x86_64-pc-windows-gnu\"\n",
    )
    .expect("ancestor Cargo target configuration must be written");
    fs::write(
        fixture.join(".cargo").join("config.toml"),
        "[build]\ntarget = [\"x86_64-pc-windows-gnu\"]\n",
    )
    .expect("project Cargo target configuration must be written");
    fixture
}

fn write_workspace_configuration_fixture(root: &Path) -> PathBuf {
    let workspace = root.join("workspace-configuration");
    let member = workspace.join("member");
    let workspace_target = if cfg!(windows) {
        "x86_64-unknown-linux-gnu"
    } else {
        "x86_64-pc-windows-gnu"
    };
    let member_target = if cfg!(windows) {
        "x86_64-pc-windows-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    fs::create_dir_all(workspace.join(".cargo"))
        .expect("workspace configuration directory must be created");
    fs::create_dir_all(member.join(".cargo"))
        .expect("member configuration directory must be created");
    fs::create_dir_all(member.join("src"))
        .expect("workspace member source directory must be created");
    fs::write(
        workspace.join("Cargo.toml"),
        "[workspace]\nmembers = [\"member\"]\nresolver = \"3\"\n",
    )
    .expect("workspace manifest must be written");
    fs::write(
        member.join("Cargo.toml"),
        "[package]\nname = \"workspace-config-member\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("workspace member manifest must be written");
    fs::write(
        workspace.join(".cargo").join("config.toml"),
        format!("[build]\ntarget = \"{workspace_target}\"\n"),
    )
    .expect("workspace Cargo configuration must be written");
    fs::write(
        member.join(".cargo").join("config.toml"),
        format!("[build]\ntarget = \"{member_target}\"\n"),
    )
    .expect("member Cargo configuration must be written");
    fs::write(
        member.join("src").join("lib.rs"),
        "#[cfg(windows)] mod windows;\n#[cfg(unix)] mod unix;\n",
    )
    .expect("workspace member library source must be written");
    fs::write(
        member.join("src").join("windows.rs"),
        "pub fn windows() {}\n",
    )
    .expect("workspace member Windows source must be written");
    fs::write(member.join("src").join("unix.rs"), "pub fn unix() {}\n")
        .expect("workspace member Unix source must be written");
    fs::canonicalize(workspace).expect("workspace configuration fixture must resolve")
}

fn write_extensionless_config_fixture(root: &Path) -> PathBuf {
    let fixture = write_target_fixture(root, "extensionless-config");
    let configuration_directory = fixture.join(".cargo");
    fs::create_dir_all(&configuration_directory)
        .expect("target configuration directory must be created");
    fs::write(
        configuration_directory.join("config"),
        "[term]\nquiet = true\n",
    )
    .expect("extensionless Cargo configuration must be written");
    fs::write(
        configuration_directory.join("config.toml"),
        "[build]\ntarget = \"x86_64-pc-windows-gnu\"\n",
    )
    .expect("suppressed TOML Cargo configuration must be written");
    fixture
}

fn write_target_fixture(root: &Path, name: &str) -> PathBuf {
    let fixture = root.join(name);
    fs::create_dir_all(fixture.join("src")).expect("target source directory must be created");
    fs::write(
        fixture.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    )
    .expect("target manifest must be written");
    fs::write(
        fixture.join("src").join("lib.rs"),
        "#[cfg(windows)] mod windows;\n#[cfg(unix)] mod unix;\n#[cfg(all(windows, unix))] mod impossible;\n#[cfg(windows)]\n#[cfg(unix)]\nmod impossible_attributes;\n",
    )
    .expect("target library source must be written");
    fs::write(
        fixture.join("src").join("windows.rs"),
        "pub fn windows() {}\n",
    )
    .expect("Windows source must be written");
    fs::write(fixture.join("src").join("unix.rs"), "pub fn unix() {}\n")
        .expect("Unix source must be written");
    fs::write(
        fixture.join("src").join("impossible.rs"),
        "pub fn impossible() {}\n",
    )
    .expect("impossible target source must be written");
    fs::write(
        fixture.join("src").join("impossible_attributes.rs"),
        "pub fn impossible_attributes() {}\n",
    )
    .expect("impossible target attribute source must be written");
    fs::canonicalize(fixture).expect("target fixture path must resolve")
}

fn write_workspace_fixture(root: &Path) -> PathBuf {
    let workspace = root.join("workspace");
    let alpha = workspace.join("alpha");
    let beta = workspace.join("beta");
    fs::create_dir_all(alpha.join("bin")).expect("workspace binary directory must be created");
    fs::create_dir_all(alpha.join("source").join("nested"))
        .expect("workspace library directory must be created");
    fs::create_dir_all(alpha.join("tests").join("nested").join("support"))
        .expect("workspace test directory must be created");
    fs::create_dir_all(beta.join("src")).expect("workspace member directory must be created");
    fs::write(
        workspace.join("Cargo.toml"),
        "[workspace]\nmembers = [\"alpha\", \"beta\"]\nresolver = \"3\"\n",
    )
    .expect("workspace manifest must be written");
    fs::write(
        alpha.join("Cargo.toml"),
        "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n\n[features]\ndefault = [\"enabled\"]\nenabled = []\n\n[lib]\npath = \"source/entry.rs\"\n\n[[bin]]\nname = \"alpha-tool\"\npath = \"bin/cli_test.rs\"\n\n[[bin]]\nname = \"alpha-selected\"\npath = \"tests/nested/selected.rs\"\n\n[[bin]]\nname = \"alpha-disabled\"\npath = \"bin/disabled.rs\"\nrequired-features = [\"experimental\"]\n\n[[test]]\nname = \"alpha-check\"\npath = \"source/check.rs\"\n",
    )
    .expect("alpha manifest must be written");
    fs::write(
        alpha.join("build.rs"),
        "std::fs::write(\"build-script-ran\", \"ran\").unwrap();\n",
    )
    .expect("workspace build script must be written");
    fs::write(
        beta.join("Cargo.toml"),
        "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("beta manifest must be written");
    fs::write(alpha.join("bin").join("cli_test.rs"), "fn main() {}\n")
        .expect("workspace binary source must be written");
    fs::write(
        alpha.join("tests").join("nested").join("selected.rs"),
        "mod helper;\nfn main() {}\n",
    )
    .expect("workspace selected source must be written");
    fs::write(
        alpha.join("tests").join("nested").join("helper.rs"),
        "pub fn selected_helper() {}\n",
    )
    .expect("workspace selected helper must be written");
    fs::write(
        alpha
            .join("tests")
            .join("nested")
            .join("support")
            .join("unused.rs"),
        "pub fn unused() {}\n",
    )
    .expect("workspace unused test source must be written");
    fs::write(alpha.join("bin").join("disabled.rs"), "fn main() {}\n")
        .expect("workspace disabled source must be written");
    fs::write(
        alpha.join("source").join("entry.rs"),
        "#[cfg(debug_assertions)] mod debug_only;\nmod helper;\n#[cfg(local_mode)]\n#[path = \"nested/custom.rs\"]\nmod custom;\n#[cfg(feature = \"extra\")] mod extra;\n#[cfg_attr(feature = \"extra\", path = \"feature_extra.rs\")] mod switch;\n#[cfg_attr(feature = \"enabled\", cfg(test))] mod cfg_attr_test;\n#[cfg(windows)] mod windows_only;\n#[cfg_attr(not(test), path = \"nested/production_feature.rs\")]\n#[cfg_attr(test, path = \"nested/test_feature.rs\")]\nmod configured;\n",
    )
    .expect("workspace library source must be written");
    fs::write(
        alpha.join("source").join("debug_only.rs"),
        "pub fn debug_only() {}\n",
    )
    .expect("workspace debug source must be written");
    fs::write(
        alpha.join("source").join("check.rs"),
        "include!(\"check_support.rs\");\n#[path = \"helper.rs\"] mod shared_helper;\n#[test] fn check() {}\n",
    )
    .expect("workspace test source must be written");
    fs::write(
        alpha.join("source").join("check_support.rs"),
        "fn check_support() {}\n",
    )
    .expect("workspace test helper must be written");
    fs::write(
        alpha.join("source").join("helper.rs"),
        "pub fn helper() {}\n",
    )
    .expect("workspace library helper must be written");
    fs::write(
        alpha.join("source").join("nested").join("inside.rs"),
        "pub fn inside() {}\n",
    )
    .expect("workspace nested source must be written");
    fs::write(
        alpha.join("source").join("nested").join("custom.rs"),
        "pub fn custom() {}\n",
    )
    .expect("workspace custom configuration source must be written");
    fs::write(
        alpha
            .join("source")
            .join("nested")
            .join("production_feature.rs"),
        "#[cfg(test)] #[path = \"test_only_helper.rs\"] mod test_only;\npub fn production_feature() {}\n",
    )
    .expect("workspace production cfg_attr source must be written");
    fs::write(alpha.join("source").join("extra.rs"), "pub fn extra() {}\n")
        .expect("workspace inactive feature source must be written");
    fs::write(
        alpha.join("source").join("switch.rs"),
        "pub fn switch() {}\n",
    )
    .expect("workspace default cfg_attr source must be written");
    fs::write(
        alpha.join("source").join("feature_extra.rs"),
        "pub fn feature_extra() {}\n",
    )
    .expect("workspace inactive cfg_attr source must be written");
    fs::write(
        alpha.join("source").join("cfg_attr_test.rs"),
        "pub fn cfg_attr_test() {}\n",
    )
    .expect("workspace cfg_attr test source must be written");
    fs::write(
        alpha.join("source").join("windows_only.rs"),
        "pub fn windows_only() {}\n",
    )
    .expect("workspace target-only source must be written");
    fs::write(
        alpha
            .join("source")
            .join("nested")
            .join("test_only_helper.rs"),
        "pub fn test_only_helper() {}\n",
    )
    .expect("workspace cfg_attr test helper must be written");
    fs::write(
        alpha.join("source").join("nested").join("test_feature.rs"),
        "pub fn test_feature() {}\n",
    )
    .expect("workspace test cfg_attr source must be written");
    fs::write(beta.join("src").join("lib.rs"), "pub fn beta() {}\n")
        .expect("workspace member source must be written");
    fs::canonicalize(workspace).expect("workspace path must resolve")
}

fn list_files(install: &Path, fixture: &Path, targets: &[&std::ffi::OsStr]) -> String {
    let output = Command::new(command_path(install))
        .arg("--list-files")
        .args(targets)
        .current_dir(fixture)
        .output()
        .expect("installed mutarust must list files");

    assert!(
        output.status.success(),
        "--list-files must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("file list must be UTF-8")
        .trim()
        .to_owned()
}

fn configuration_error(
    install: &Path,
    fixture: &Path,
    source: &Path,
    configuration: &Path,
) -> String {
    let output = Command::new(command_path(install))
        .args(["--config"])
        .arg(configuration)
        .arg(source)
        .current_dir(fixture)
        .output()
        .expect("installed mutarust must start with invalid configuration");

    assert!(
        !output.status.success(),
        "invalid configuration {} must fail: stdout: {}; stderr: {}",
        configuration.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stderr)
        .expect("configuration error output must be UTF-8")
        .trim()
        .to_owned()
}

fn list_files_with_cargo_home(install: &Path, fixture: &Path, cargo_home: &Path) -> String {
    let output = Command::new(command_path(install))
        .arg("--list-files")
        .current_dir(fixture)
        .env("CARGO_HOME", cargo_home)
        .output()
        .expect("installed mutarust must list files");

    assert!(output.status.success(), "--list-files must succeed");
    String::from_utf8(output.stdout)
        .expect("file list must be UTF-8")
        .trim()
        .to_owned()
}

fn list_files_error(install: &Path, fixture: &Path) -> String {
    let output = Command::new(command_path(install))
        .arg("--list-files")
        .current_dir(fixture)
        .output()
        .expect("installed mutarust must start");

    assert!(!output.status.success(), "--list-files must fail");
    String::from_utf8(output.stderr)
        .expect("error output must be UTF-8")
        .trim()
        .to_owned()
}

fn list_files_error_with_build_target(install: &Path, fixture: &Path) -> String {
    let output = Command::new(command_path(install))
        .arg("--list-files")
        .current_dir(fixture)
        .env("CARGO_BUILD_TARGET", "x86_64-pc-windows-gnu")
        .output()
        .expect("installed mutarust must start");

    assert!(
        !output.status.success(),
        "--list-files must reject invalid Cargo configuration"
    );
    String::from_utf8(output.stderr)
        .expect("error output must be UTF-8")
        .trim()
        .to_owned()
}

fn register_package_cleanup() {
    PACKAGE_CLEANUP_REGISTERED.get_or_init(|| {
        let registered = unsafe { libc::atexit(clean_package_target_at_exit) };
        assert_eq!(registered, 0, "package target cleanup must register");
    });
}

extern "C" fn clean_package_target_at_exit() {
    if let Some(target) = PACKAGE_TARGET.get() {
        let slot = match target.try_lock() {
            Ok(slot) => Some(slot),
            Err(TryLockError::Poisoned(error)) => Some(error.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        };
        if let Some(mut slot) = slot {
            drop(slot.take());
        }
    }
}

fn package_crate(package_target: &Path) -> PathBuf {
    register_package_cleanup();
    let package_directory = package_target.join("package");
    fs::create_dir_all(&package_directory).expect("package archive directory must be created");
    let package_artifact =
        package_directory.join(format!("mutarust-{}.crate", env!("CARGO_PKG_VERSION")));
    let package_root = package_target.join("package-root");
    let mut shared = PACKAGE_TARGET
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let target = match shared.take() {
        Some(target) if clean_package_target(&target) => target,
        Some(target) => {
            drop(target);
            package_build_target()
        }
        None => package_build_target(),
    };
    let package_status = Command::new(env!("CARGO"))
        .args([
            "package",
            "--manifest-path",
            concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
            "--allow-dirty",
            "--locked",
        ])
        .env("CARGO_TARGET_DIR", &*target)
        .status()
        .expect("cargo package must start");
    assert!(package_status.success(), "cargo package must succeed");

    let verified_artifact = target
        .join("package")
        .join(format!("mutarust-{}.crate", env!("CARGO_PKG_VERSION")));
    fs::copy(verified_artifact, &package_artifact)
        .expect("verified package artifact must be copied");
    fs::create_dir_all(&package_root).expect("package root must be created");
    let unpack_status = Command::new("tar")
        .args(["-xzf"])
        .arg(&package_artifact)
        .args(["-C"])
        .arg(&package_root)
        .arg("--strip-components=1")
        .status()
        .expect("package extractor must start");

    assert!(unpack_status.success(), "package artifact must unpack");
    *shared = Some(target);
    package_root
}

fn clean_package_target(target: &Path) -> bool {
    let package_directory = target.join("package");
    let manifest = package_directory
        .join(format!("mutarust-{}", env!("CARGO_PKG_VERSION")))
        .join("Cargo.toml");
    if !manifest.is_file() {
        return false;
    }
    let cleaned = Command::new(env!("CARGO"))
        .args(["clean", "-p", "mutarust", "--manifest-path"])
        .arg(manifest)
        .arg("--locked")
        .env("CARGO_TARGET_DIR", target)
        .status();
    matches!(cleaned, Ok(status) if status.success())
        && fs::remove_dir_all(package_directory).is_ok()
}

fn package_build_target() -> SmokeRoot {
    let parent = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(&parent)
        .and_then(|()| smoke_root_in(&parent))
        .unwrap_or_else(|target_error| {
            smoke_root_in(&env::temp_dir()).unwrap_or_else(|temp_error| {
                panic!(
                    "package target root must be created: target directory: {target_error}; temporary directory: {temp_error}"
                )
            })
        })
}

fn smoke_root() -> SmokeRoot {
    smoke_root_in(&env::temp_dir()).expect("smoke test root must be created")
}

fn smoke_root_in(parent: &Path) -> std::io::Result<SmokeRoot> {
    loop {
        let root = smoke_root_name(parent);

        match fs::create_dir(&root) {
            Ok(()) => return Ok(SmokeRoot(root)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

fn smoke_root_name(parent: &Path) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time must be after the Unix epoch")
        .as_nanos();
    let sequence = NEXT_SMOKE_ROOT.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        "mutarust-install-smoke-{}-{nonce}-{sequence}",
        std::process::id(),
    ))
}

fn command_path(install: &Path) -> PathBuf {
    let name = if cfg!(windows) {
        "mutarust.exe"
    } else {
        "mutarust"
    };
    install.join("bin").join(name)
}
