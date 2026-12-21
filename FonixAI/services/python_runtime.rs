// Port of FONIX-GEN1/Fonix/services/python-runtime.js.
// Finds the bundled Python and points a bundled venv's pyvenv.cfg `home` at it,
// falling back to running the interpreter with __PYVENV_LAUNCHER__ when the
// install folder is read-only. Spawning Python is left to the caller.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Map, Value};

/// The first candidate folder that contains `python/`.
pub fn find_python_runtime_root(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|dir| dir.join("python").exists()).cloned()
}

/// Interpreter folder (`home`): `python/` on Windows, `python/bin` elsewhere.
pub fn python_home_dir(root: &Path) -> PathBuf {
    if cfg!(windows) { root.join("python") } else { root.join("python").join("bin") }
}

fn normalize_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// On Windows the case of a path does not matter; everywhere else it does.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let x = normalize_path(a).to_string_lossy().to_string();
    let y = normalize_path(b).to_string_lossy().to_string();
    if cfg!(windows) { x.to_lowercase() == y.to_lowercase() } else { x == y }
}

fn home_line(line: &str) -> Option<String> {
    let rest = line.strip_prefix("home")?;
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=')?;
    Some(rest.trim().to_string())
}

/// Point the venv's pyvenv.cfg `home` at the bundled Python.
/// Returns `ok`, `readonly` (old home and the folder refuses the write) or
/// `broken` (no bundled Python, or no pyvenv.cfg).
pub fn relocate_venv_status(venv_root: &Path, _label: &str, python_home: Option<&Path>) -> &'static str {
    let cfg_path = venv_root.join("venv").join("pyvenv.cfg");
    let Some(home) = python_home else {
        return "broken";
    };
    let Ok(cfg) = fs::read_to_string(&cfg_path) else {
        return "broken";
    };
    let mut lines: Vec<String> = cfg.split('\n').map(str::to_string).collect();
    let found = lines.iter().position(|line| home_line(line).is_some());
    if let Some(index) = found {
        if let Some(current) = home_line(&lines[index]) {
            if same_path(Path::new(&current), home) {
                return "ok";
            }
        }
        lines[index] = format!("home = {}", home.to_string_lossy());
        let next = lines.join("\n");
        match fs::write(&cfg_path, next) {
            Ok(()) => "ok",
            Err(_) => "readonly",
        }
    } else {
        let next = format!("home = {}\n{}", home.to_string_lossy(), cfg);
        match fs::write(&cfg_path, next) {
            Ok(()) => "ok",
            Err(_) => "readonly",
        }
    }
}

/// Old true/false answer: `relocate_venv_status` is `ok`.
pub fn relocate_venv(venv_root: &Path, label: &str, python_home: Option<&Path>) -> bool {
    relocate_venv_status(venv_root, label, python_home) == "ok"
}

#[derive(Clone, Debug)]
pub struct VenvLaunch {
    pub python: Option<String>,
    pub env: Map<String, Value>,
    pub mode: Option<&'static str>,
    pub venv_python: String,
    pub problem: Option<String>,
}

impl VenvLaunch {
    fn none(venv_python: String, problem: String) -> Self {
        Self { python: None, env: Map::new(), mode: None, venv_python, problem: Some(problem) }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "python": self.python,
            "env": Value::Object(self.env.clone()),
            "mode": self.mode,
            "venvPython": self.venv_python,
            "problem": self.problem,
        })
    }
}

fn launcher_cache() -> &'static Mutex<HashMap<String, VenvLaunch>> {
    static CACHE: OnceLock<Mutex<HashMap<String, VenvLaunch>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// How to run a bundled venv's Python:
/// `venv` = the normal per-user install, `launcher` = run the bundled
/// interpreter with __PYVENV_LAUNCHER__ set, `None` = a `problem` explains it.
pub fn venv_launch(venv_root: &Path, label: &str, python_home: Option<&Path>) -> VenvLaunch {
    let venv_python = venv_root
        .join("venv")
        .join(if cfg!(windows) { "Scripts" } else { "bin" })
        .join(if cfg!(windows) { "python.exe" } else { "python" });
    let venv_python_text = venv_python.to_string_lossy().to_string();
    if !venv_python.exists() {
        return VenvLaunch::none(venv_python_text.clone(), format!("{venv_python_text} nahi mili"));
    }

    let home = python_home;
    let base = home.filter(|_| cfg!(windows)).map(|dir| dir.join("python.exe"));
    if home.is_none() || base.as_ref().is_some_and(|path| !path.exists()) {
        return VenvLaunch::none(venv_python_text, "bundled Python (python-runtime) nahi mila".to_string());
    }

    let key = normalize_path(venv_root).to_string_lossy().to_lowercase();
    if let Some(remembered) = launcher_cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return remembered.clone();
    }

    let status = relocate_venv_status(venv_root, label, home);
    if status == "ok" {
        return VenvLaunch { python: Some(venv_python_text.clone()), env: Map::new(), mode: Some("venv"), venv_python: venv_python_text, problem: None };
    }
    if status == "broken" {
        let cfg = venv_root.join("venv").join("pyvenv.cfg");
        return VenvLaunch::none(venv_python_text, format!("{} nahi parhi ja saki", cfg.to_string_lossy()));
    }
    let Some(base) = base else {
        return VenvLaunch::none(venv_python_text, "pyvenv.cfg purani hai aur install folder likhne nahi deta".to_string());
    };

    let mut env = Map::new();
    env.insert("__PYVENV_LAUNCHER__".to_string(), Value::String(venv_python_text.clone()));
    let spec = VenvLaunch {
        python: Some(base.to_string_lossy().to_string()),
        env,
        mode: Some("launcher"),
        venv_python: venv_python_text,
        problem: None,
    };
    launcher_cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key, spec.clone());
    spec
}

/// The bundled Python environment: a copy of `base_env` without any old
/// __PYVENV_LAUNCHER__, with the launch's own variables on top.
pub fn python_spawn_env(base_env: &Map<String, Value>, launch: &VenvLaunch) -> Map<String, Value> {
    let mut env = base_env.clone();
    env.remove("__PYVENV_LAUNCHER__");
    for (key, value) in &launch.env {
        env.insert(key.clone(), value.clone());
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fonix-python-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_the_first_runtime_with_a_python_folder() {
        let dir = temp_dir("find");
        let empty = dir.join("empty");
        let runtime = dir.join("python-runtime");
        fs::create_dir_all(&empty).unwrap();
        fs::create_dir_all(runtime.join("python")).unwrap();
        let found = find_python_runtime_root(&[empty.clone(), runtime.clone()]);
        assert_eq!(found, Some(runtime));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rewrites_pyvenv_home_and_is_idempotent() {
        let dir = temp_dir("cfg");
        let venv = dir.join("voice-runtime");
        fs::create_dir_all(venv.join("venv")).unwrap();
        fs::write(venv.join("venv").join("pyvenv.cfg"), "home = C:\\Old\\Python\r\ninclude-system-site-packages = false\r\n").unwrap();
        let home = dir.join("python-runtime").join("python");
        assert_eq!(relocate_venv_status(&venv, "Voice", Some(&home)), "ok");
        let cfg = fs::read_to_string(venv.join("venv").join("pyvenv.cfg")).unwrap();
        assert!(cfg.starts_with(&format!("home = {}", home.to_string_lossy())));
        assert!(cfg.contains("include-system-site-packages = false"));
        assert_eq!(relocate_venv_status(&venv, "Voice", Some(&home)), "ok");
        assert_eq!(relocate_venv_status(&venv, "Voice", None), "broken");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_interpreter_is_a_problem_not_a_panic() {
        let dir = temp_dir("missing");
        let launch = venv_launch(&dir, "Voice", None);
        assert_eq!(launch.mode, None);
        assert!(launch.problem.is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_env_drops_a_stale_launcher() {
        let mut base = Map::new();
        base.insert("__PYVENV_LAUNCHER__".into(), json!("C:\\old\\python.exe"));
        base.insert("PATH".into(), json!("C:\\Windows"));
        let mut launch = VenvLaunch {
            python: Some("C:\\python.exe".into()),
            env: Map::new(),
            mode: Some("venv"),
            venv_python: "C:\\venv\\python.exe".into(),
            problem: None,
        };
        let env = python_spawn_env(&base, &launch);
        assert!(env.get("__PYVENV_LAUNCHER__").is_none());
        launch.env.insert("__PYVENV_LAUNCHER__".into(), json!("C:\\venv\\python.exe"));
        let env = python_spawn_env(&base, &launch);
        assert_eq!(env["__PYVENV_LAUNCHER__"], "C:\\venv\\python.exe");
    }
}
