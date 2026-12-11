//! CLI-level tests: the compiled `redku-redux-setup` binary run as a
//! subprocess against a temp HOME/XDG tree with PATH-stubbed build tools.
//! A successful end-to-end `install` cannot run here — the pinned model
//! SHA-256 would need a preimage of the stub file — so the success path is
//! covered by the unit tests with an injected checksum, and the binary is
//! exercised for help/errors, the checksum-failure publish-nothing path,
//! and check-remove/remove against a hand-built Python-shaped receipt.

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> TempDir {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = env::temp_dir().join(format!(
            "redku-redux-setup-cli-{}-{label}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct Tree {
    home: PathBuf,
    data: PathBuf,
    config: PathBuf,
    state: PathBuf,
}

impl Tree {
    fn new(root: &Path) -> Tree {
        Tree {
            home: root.join("home"),
            data: root.join("data"),
            config: root.join("config"),
            state: root.join("state"),
        }
    }

    fn model(&self) -> PathBuf {
        self.data.join("voxtype/models/redux-packed.gguf")
    }
    fn client(&self) -> PathBuf {
        self.home.join(".local/bin/voxtype-redux")
    }
    fn worker(&self) -> PathBuf {
        self.data.join("voxtype-redux/adapter.py")
    }
    fn library(&self) -> PathBuf {
        self.data.join("voxtype-redux/runtime/libparakeet.so")
    }
    fn license(&self) -> PathBuf {
        self.data.join("voxtype-redux/NOTICE.md")
    }
    fn unit(&self) -> PathBuf {
        self.config.join("systemd/user/voxtype-redux.service")
    }
    fn receipt(&self) -> PathBuf {
        self.data.join("voxtype-redux/hub-install.json")
    }
    fn installed(&self) -> Vec<PathBuf> {
        vec![
            self.model(),
            self.client(),
            self.worker(),
            self.library(),
            self.license(),
            self.unit(),
            self.receipt(),
        ]
    }
}

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_redku-redux-setup"))
}

fn run(tree: &Tree, program: &Path, args: &[&str], path_var: &str) -> Output {
    Command::new(program)
        .args(args)
        .env_clear()
        .env("HOME", &tree.home)
        .env("XDG_DATA_HOME", &tree.data)
        .env("XDG_CONFIG_HOME", &tree.config)
        .env("XDG_STATE_HOME", &tree.state)
        .env("PATH", path_var)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

const REAL_PATH: &str = "/usr/bin:/bin";

#[test]
fn help_exits_zero_with_the_argparse_text() {
    let root = TempDir::new("help");
    let tree = Tree::new(&root.path);
    for flag in ["--help", "-h"] {
        let output = run(&tree, &binary(), &[flag], REAL_PATH);
        assert_eq!(output.status.code(), Some(0), "{flag}");
        assert_eq!(
            stdout(&output),
            "usage: redku-redux-setup [-h] {install,check-remove,remove}\n\nTransactional user installation for the Hub's Redux adapter option.\n\npositional arguments:\n  {install,check-remove,remove}\n\noptions:\n  -h, --help            show this help message and exit\n"
        );
        assert!(stderr(&output).is_empty());
    }
}

#[test]
fn argument_errors_exit_two_on_stderr() {
    let root = TempDir::new("args");
    let tree = Tree::new(&root.path);
    let cases: Vec<(Vec<&str>, &str)> = vec![
        (vec![], "the following arguments are required: action"),
        (
            vec!["bogus"],
            "argument action: invalid choice: 'bogus' (choose from 'install', 'check-remove', 'remove')",
        ),
        (vec!["install", "extra"], "unrecognized arguments: extra"),
    ];
    for (args, message) in cases {
        let output = run(&tree, &binary(), &args, REAL_PATH);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(
            stderr(&output),
            format!(
                "usage: redku-redux-setup [-h] {{install,check-remove,remove}}\nredku-redux-setup: error: {message}\n"
            )
        );
        assert!(stdout(&output).is_empty());
    }
}

#[test]
fn check_remove_without_a_receipt_is_refused() {
    let root = TempDir::new("noreceipt");
    let tree = Tree::new(&root.path);
    for action in ["check-remove", "remove"] {
        let output = run(&tree, &binary(), &[action], REAL_PATH);
        assert_eq!(output.status.code(), Some(1), "{action}");
        assert_eq!(
            stderr(&output),
            "Redux was not installed from Redku Settings, so there is nothing to remove\n"
        );
    }
}

fn sha256sum(path: &Path) -> Option<String> {
    let output = Command::new("sha256sum").arg(path).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace().next().map(str::to_string)
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn check_remove_and_remove_against_a_python_shaped_receipt() {
    let root = TempDir::new("receipt");
    let tree = Tree::new(&root.path);
    let files: Vec<(PathBuf, &[u8])> = vec![
        (tree.model(), b"model bytes"),
        (tree.library(), b"library"),
        (tree.client(), b"adapter"),
        (tree.worker(), b"adapter"),
        (tree.unit(), b"unit"),
        (tree.license(), b"notice"),
    ];
    let mut receipt = String::from("{\n  \"owner\": \"redku-redux-v1\",\n  \"files\": {\n");
    for (index, (path, bytes)) in files.iter().enumerate() {
        write(path, bytes);
        let Some(hash) = sha256sum(path) else {
            return; // sha256sum unavailable in this environment
        };
        receipt.push_str(&format!("    \"{}\": \"{}\"", path.display(), hash));
        if index + 1 < files.len() {
            receipt.push(',');
        }
        receipt.push('\n');
    }
    receipt.push_str("  }\n}\n");
    write(&tree.receipt(), receipt.as_bytes());
    let unrelated = tree.model().parent().unwrap().join("keep.gguf");
    write(&unrelated, b"keep");

    let output = run(&tree, &binary(), &["check-remove"], REAL_PATH);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).is_empty());

    write(&tree.client(), b"user edited");
    let output = run(&tree, &binary(), &["check-remove"], REAL_PATH);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains(&format!(
        "Redux file was changed; leaving installation intact: {}",
        tree.client().display()
    )));
    let output = run(&tree, &binary(), &["remove"], REAL_PATH);
    assert_eq!(output.status.code(), Some(1));
    for path in tree.installed() {
        assert!(path.exists(), "{}", path.display());
    }

    write(&tree.client(), b"adapter");
    let output = run(&tree, &binary(), &["remove"], REAL_PATH);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    for path in tree.installed() {
        assert!(!path.exists(), "{}", path.display());
    }
    assert!(unrelated.exists());
}

fn write_stub(bin: &Path, name: &str, body: &str) {
    fs::create_dir_all(bin).unwrap();
    let path = bin.join(name);
    fs::write(&path, body).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn install_with_a_wrong_model_checksum_publishes_nothing() {
    // The production binary runs the real dlopen ABI probe, so the cmake
    // stub must compile a real (tiny) shared library; skip without a cc.
    if Command::new("cc").arg("--version").output().is_err() {
        return;
    }
    let root = TempDir::new("badmodel");
    let tree = Tree::new(&root.path);
    // The binary sits beside the assets, exactly like setup.py did, so the
    // stage directory is this temp assets dir.
    let stage = root.path.join("assets");
    fs::create_dir_all(&stage).unwrap();
    fs::write(stage.join("adapter.py"), b"adapter").unwrap();
    fs::write(stage.join("UPSTREAM.md"), b"upstream").unwrap();
    fs::write(stage.join("LICENSE"), b"license").unwrap();
    let program = stage.join("redku-redux-setup");
    fs::copy(binary(), &program).unwrap();

    let bin = root.path.join("stub-bin");
    write_stub(
        &bin,
        "git",
        "#!/bin/sh\nlast=\"\"\nfor a in \"$@\"; do last=\"$a\"; done\n\
         if [ \"$1\" = \"init\" ]; then\n\
           mkdir -p \"$last/third_party/ggml\"\n\
           printf 'native license' > \"$last/LICENSE\"\n\
           printf 'ggml license' > \"$last/third_party/ggml/LICENSE\"\n\
         fi\nexit 0\n",
    );
    write_stub(
        &bin,
        "cmake",
        "#!/bin/sh\nif [ \"$1\" = \"--build\" ]; then\n\
           printf '%s\\n' '[100%] Linking'\n\
           mkdir -p \"$2\"\n\
           printf '%s\\n' 'int parakeet_capi_abi_version(void){return 10;}' 'void parakeet_capi_set_concurrency(int n){(void)n;}' > \"$2/probe.c\"\n\
           cc -shared -fPIC -o \"$2/libparakeet.so\" \"$2/probe.c\"\n\
         fi\nexit 0\n",
    );
    write_stub(
        &bin,
        "curl",
        "#!/bin/sh\nout=\"\"\nprev=\"\"\nfor a in \"$@\"; do\n\
           if [ \"$prev\" = \"-o\" ]; then out=\"$a\"; fi\n\
           prev=\"$a\"\n\
         done\nprintf 'not the pinned model' > \"$out\"\nexit 0\n",
    );
    let path_var = format!("{}:{REAL_PATH}", bin.display());

    let output = run(&tree, &program, &["install"], &path_var);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stderr(&output),
        "Redux model checksum mismatch; nothing was installed\n"
    );
    let out = stdout(&output);
    assert!(out.contains("stage: fetch"), "{out}");
    assert!(out.contains("stage: download"), "{out}");
    assert!(!out.contains("stage: install"), "{out}");
    for path in tree.installed() {
        assert!(!path.exists(), "{}", path.display());
    }
}
