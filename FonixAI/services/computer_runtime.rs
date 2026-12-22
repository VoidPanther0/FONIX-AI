// Port of FONIX-GEN1/Fonix/services/computer-runtime.js.
//
// Finds the Python and Tesseract for the computer-use sidecar, describes what
// is missing, restores the user's cursor scheme and kills a sidecar's whole
// process tree. A bundled venv built against another install has its
// pyvenv.cfg home re-pointed at this one first (python-runtime.js did the same).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

pub struct RuntimePaths<'a> {
    pub resources_dir: Option<&'a Path>,
    pub repo_root: &'a Path,
    pub python_runtime_root: Option<&'a Path>,
}

pub struct Launch {
    pub python: Option<PathBuf>,
    pub env: Value,
    pub mode: Option<String>,
    pub problem: Option<String>,
}

impl Launch {
    pub fn to_json(&self) -> Value {
        json!({
            "python": self.python.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "env": &self.env,
            "mode": self.mode.as_deref(),
            "problem": self.problem.as_deref(),
        })
    }
}

fn first_existing(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.exists()).cloned()
}

/// Bundled computer-runtime root, or None.
pub fn find_computer_runtime_root(paths: &RuntimePaths) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(resources) = paths.resources_dir {
        candidates.push(resources.join("computer-runtime"));
    }
    candidates.push(paths.repo_root.join("resources").join("computer-runtime"));
    candidates.push(paths.repo_root.join("computer-runtime"));
    first_existing(&candidates)
}

/// The lab venv lives next to the repo, not inside it, hence two levels up.
pub fn lab_venv_candidates(repo_root: &Path) -> Vec<PathBuf> {
    let exe = if cfg!(windows) {
        Path::new(".venv").join("Scripts").join("python.exe")
    } else {
        Path::new(".venv").join("bin").join("python")
    };
    let roots = [
        repo_root.join("..").join("..").join("agent-s-lab"),
        repo_root.join("..").join("agent-s-lab"),
        repo_root.join("agent-s-lab"),
    ];
    roots.iter().map(|root| root.join(&exe)).collect()
}

fn venv_python(venv_root: &Path) -> PathBuf {
    venv_root
        .join("venv")
        .join(if cfg!(windows) { "Scripts" } else { "bin" })
        .join(if cfg!(windows) { "python.exe" } else { "python" })
}

fn python_runtime_home(root: Option<&Path>) -> Option<PathBuf> {
    let root = root?;
    Some(if cfg!(windows) {
        root.join("python")
    } else {
        root.join("python").join("bin")
    })
}

fn same_path(a: &Path, b: &Path) -> bool {
    let a = a.to_string_lossy();
    let b = b.to_string_lossy();
    if cfg!(windows) {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    }
}

fn read_cfg_home(cfg: &str) -> Option<String> {
    for line in cfg.lines() {
        let Some(rest) = line.strip_prefix("home") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        return Some(rest.trim().to_string());
    }
    None
}

/// The bundled venv's Python, or a problem explaining why it cannot run.
pub fn venv_launch(venv_root: &Path, python_runtime_root: Option<&Path>) -> Launch {
    let venv_python = venv_python(venv_root);
    let none = |problem: String| Launch {
        python: None,
        env: json!({}),
        mode: None,
        problem: Some(problem),
    };
    if !venv_python.exists() {
        return none(format!("{} not found", venv_python.display()));
    }
    let Some(home) = python_runtime_home(python_runtime_root) else {
        return none("bundled Python (python-runtime) not found".into());
    };
    #[cfg(windows)]
    {
        if !home.join("python.exe").exists() {
            return none("bundled Python (python-runtime) not found".into());
        }
    }
    let cfg_path = venv_root.join("venv").join("pyvenv.cfg");
    let Ok(cfg) = fs::read_to_string(&cfg_path) else {
        return none(format!("{} could not be read", cfg_path.display()));
    };
    match read_cfg_home(&cfg) {
        Some(current) if same_path(Path::new(current.trim()), &home) => Launch {
            python: Some(venv_python.clone()),
            env: json!({}),
            mode: Some("venv".into()),
            problem: None,
        },
        // The venv shipped from another machine: point it at this install.
        Some(_) => {
            if crate::services::python_runtime::relocate_venv(venv_root, "Computer Runtime", Some(&home)) {
                Launch {
                    python: Some(venv_python.clone()),
                    env: json!({}),
                    mode: Some("venv".into()),
                    problem: None,
                }
            } else {
                none("pyvenv.cfg home points at another Python and could not be updated".into())
            }
        }
        None => none("pyvenv.cfg has no home line".into()),
    }
}

pub fn resolve_launch(paths: &RuntimePaths) -> Launch {
    if let Some(override_path) = std::env::var_os("STONIC_COMPUTER_PYTHON").map(PathBuf::from) {
        if override_path.exists() {
            return Launch {
                python: Some(override_path),
                env: json!({}),
                mode: Some("override".into()),
                problem: None,
            };
        }
    }
    let root = find_computer_runtime_root(paths);
    let mut problem = "computer-runtime folder not found".to_string();
    if let Some(root) = root.as_deref() {
        let bundled = venv_launch(root, paths.python_runtime_root);
        if bundled.python.is_some() {
            return bundled;
        }
        if let Some(text) = bundled.problem {
            problem = text;
        }
    }
    match first_existing(&lab_venv_candidates(paths.repo_root)) {
        Some(lab) => Launch {
            python: Some(lab),
            env: json!({}),
            mode: Some("lab".into()),
            problem: None,
        },
        None => Launch {
            python: None,
            env: json!({}),
            mode: None,
            problem: Some(problem),
        },
    }
}

pub fn resolve_python(paths: &RuntimePaths) -> Option<PathBuf> {
    resolve_launch(paths).python
}

/// tesseract path, or None (the agent still runs without OCR).
pub fn resolve_tesseract(paths: &RuntimePaths) -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("STONIC_COMPUTER_TESSERACT").map(PathBuf::from) {
        if value.exists() {
            return Some(value);
        }
    }
    let mut candidates = Vec::new();
    if let Some(root) = find_computer_runtime_root(paths) {
        candidates.push(
            root.join("tesseract")
                .join(if cfg!(windows) { "tesseract.exe" } else { "tesseract" }),
        );
    }
    if cfg!(windows) {
        candidates.push(PathBuf::from(r"C:\Program Files\Tesseract-OCR\tesseract.exe"));
    } else {
        candidates.push(PathBuf::from("/usr/local/bin/tesseract"));
        candidates.push(PathBuf::from("/opt/homebrew/bin/tesseract"));
    }
    first_existing(&candidates)
}

/// runner.py: inside resources when packaged, in the repo in development.
pub fn resolve_runner_script(paths: &RuntimePaths) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(resources) = paths.resources_dir {
        candidates.push(resources.join("stonic-computer").join("runner.py"));
    }
    candidates.push(paths.repo_root.join("resources").join("stonic-computer").join("runner.py"));
    candidates.push(paths.repo_root.join("stonic-computer").join("runner.py"));
    first_existing(&candidates)
}

/// What was found and what was not, for a human reading the answer.
pub fn describe_runtime(paths: &RuntimePaths) -> Value {
    let launch = resolve_launch(paths);
    let runner = resolve_runner_script(paths);
    let python_text = launch.python.as_ref().map(|p| p.to_string_lossy().into_owned());
    let mut missing: Vec<String> = Vec::new();
    if python_text.is_none() {
        let checked = lab_venv_candidates(paths.repo_root)
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" | ");
        missing.push(format!(
            "Python (computer-runtime): neither the bundled venv ({}) nor the lab venv could run. Run `npm run build:computer-runtime`, or set STONIC_COMPUTER_PYTHON. Checked: {checked}",
            launch.problem.as_deref().unwrap_or("unknown")
        ));
    }
    if runner.is_none() {
        missing.push("runner.py: stonic-computer/runner.py not found.".into());
    }
    json!({
        "ok": missing.is_empty(),
        "python": python_text,
        "env": &launch.env,
        "launchMode": launch.mode.as_deref(),
        "runner": runner.as_ref().map(|p| p.to_string_lossy().into_owned()),
        "tesseract": resolve_tesseract(paths).map(|p| p.to_string_lossy().into_owned()),
        "missing": missing,
    })
}

fn apply_spawn_env(cmd: &mut Command, launch: &Launch) {
    // An inherited launcher variable would make the interpreter think it is
    // some other venv.
    cmd.env_remove("__PYVENV_LAUNCHER__");
    if let Some(env) = launch.env.as_object() {
        for (key, value) in env {
            if let Some(value) = value.as_str() {
                cmd.env(key, value);
            }
        }
    }
}

/// Put the user's own cursor scheme back (backstop for a killed sidecar).
/// Returns true when the restore was started (Windows + a Python was found).
pub fn restore_system_cursors(paths: &RuntimePaths) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let launch = resolve_launch(paths);
    let Some(python) = &launch.python else {
        return false;
    };
    let mut cmd = Command::new(python);
    cmd.arg("-c")
        .arg("import ctypes; ctypes.windll.user32.SystemParametersInfoW(0x57, 0, None, 0)")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_spawn_env(&mut cmd, &launch);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
    }
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            true
        }
        Err(_) => false,
    }
}

/// Kill the whole process tree, not just the pid we spawned: the venv
/// trampoline is a parent of the real interpreter. `sync` is for the app-quit
/// path, where an async kill never gets to run.
pub fn kill_process_tree(pid: u32, sync: bool) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let pid_text = pid.to_string();
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", pid_text.as_str(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        if sync {
            cmd.status().map(|status| status.success()).unwrap_or(false)
        } else {
            match cmd.spawn() {
                Ok(mut child) => {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    true
                }
                Err(_) => false,
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = sync;
        let group = format!("-{pid}");
        let group_ok = Command::new("kill")
            .args(["-9", group.as_str()])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if group_ok {
            return true;
        }
        let pid_text = pid.to_string();
        Command::new("kill")
            .args(["-9", pid_text.as_str()])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }
}
