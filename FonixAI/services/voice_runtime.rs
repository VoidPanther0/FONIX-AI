// Port of FONIX-GEN1/Fonix/services/voice-runtime.js.
//
// Finds the Python that runs the voice engine (the bundled voice-runtime venv,
// or Voice Lab's venv in development), the engine script, and reads the
// installer's bytecode marker. The pyvenv.cfg home repair from python-runtime.js
// is here too; the engine itself is spawned by voice_beta_manager.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// Where the runtime folders may live. `packaged` is the JS
/// `process.resourcesPath && !process.defaultApp`.
pub struct RuntimePaths<'a> {
    pub resources_dir: Option<&'a Path>,
    pub repo_root: &'a Path,
    pub python_runtime_root: Option<&'a Path>,
    pub packaged: bool,
}

pub struct Launch {
    pub python: Option<PathBuf>,
    pub env: Value,
    pub mode: Option<String>,
    pub venv_python: Option<PathBuf>,
    pub problem: Option<String>,
}

impl Launch {
    pub fn to_json(&self) -> Value {
        json!({
            "python": self.python.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "env": &self.env,
            "mode": self.mode.as_deref(),
            "venvPython": self.venv_python.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "problem": self.problem.as_deref(),
        })
    }
}

fn first_existing(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.exists()).cloned()
}

/// Bundled voice-runtime root, or None.
pub fn find_voice_runtime_root(paths: &RuntimePaths) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(resources) = paths.resources_dir {
        candidates.push(resources.join("voice-runtime"));
    }
    candidates.push(paths.repo_root.join("resources").join("voice-runtime"));
    candidates.push(paths.repo_root.join("voice-runtime"));
    first_existing(&candidates)
}

/// Voice Lab's venv: a sibling of the repo in development.
pub fn lab_venv_candidates(repo_root: &Path) -> Vec<PathBuf> {
    let exe = if cfg!(windows) {
        Path::new(".venv").join("Scripts").join("python.exe")
    } else {
        Path::new(".venv").join("bin").join("python")
    };
    vec![
        repo_root.join("..").join("voice-lab").join(&exe),
        repo_root.join("voice-lab").join(&exe),
    ]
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
        venv_python: Some(venv_python.clone()),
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
        // A folder without python.exe (antivirus) would kill the redirector.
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
            venv_python: Some(venv_python.clone()),
            problem: None,
        },
        Some(_) => {
            // Repair a stale home left by an install built on another machine.
            if crate::services::python_runtime::relocate_venv(venv_root, "voice-runtime", Some(&home)) {
                Launch {
                    python: Some(venv_python.clone()),
                    env: json!({}),
                    mode: Some("venv".into()),
                    venv_python: Some(venv_python.clone()),
                    problem: None,
                }
            } else {
                none(format!("pyvenv.cfg could not be rewritten to {}", home.display()))
            }
        }
        None => none("pyvenv.cfg has no home line".into()),
    }
}

pub fn resolve_launch(paths: &RuntimePaths) -> Launch {
    if let Some(override_path) = std::env::var_os("STONIC_VOICE_PYTHON").map(PathBuf::from) {
        if override_path.exists() {
            return Launch {
                python: Some(override_path.clone()),
                env: json!({}),
                mode: Some("override".into()),
                venv_python: Some(override_path),
                problem: None,
            };
        }
    }
    let root = find_voice_runtime_root(paths);
    let mut problem = "voice-runtime folder not found".to_string();
    if let Some(root) = root.as_deref() {
        let bundled = venv_launch(root, paths.python_runtime_root);
        if bundled.python.is_some() {
            return bundled;
        }
        if let Some(text) = bundled.problem {
            problem = text;
        }
    }
    // A packaged app never has the lab venv; that path is for development only.
    if paths.packaged {
        return Launch {
            python: None,
            env: json!({}),
            mode: None,
            venv_python: None,
            problem: Some(problem),
        };
    }
    match first_existing(&lab_venv_candidates(paths.repo_root)) {
        Some(lab) => Launch {
            python: Some(lab.clone()),
            env: json!({}),
            mode: Some("lab".into()),
            venv_python: Some(lab),
            problem: None,
        },
        None => Launch {
            python: None,
            env: json!({}),
            mode: None,
            venv_python: None,
            problem: Some(problem),
        },
    }
}

pub fn resolve_python(paths: &RuntimePaths) -> Option<PathBuf> {
    resolve_launch(paths).python
}

/// server.py: inside resources when packaged, in the repo in development.
pub fn resolve_server_script(paths: &RuntimePaths) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(resources) = paths.resources_dir {
        candidates.push(resources.join("stonic-voice").join("server.py"));
    }
    candidates.push(paths.repo_root.join("resources").join("stonic-voice").join("server.py"));
    candidates.push(paths.repo_root.join("stonic-voice").join("server.py"));
    first_existing(&candidates)
}

fn read_pyvenv_version(cfg: &str) -> Option<(String, String)> {
    for line in cfg.lines() {
        let rest = if let Some(rest) = line.strip_prefix("version_info") {
            rest
        } else if let Some(rest) = line.strip_prefix("version") {
            rest
        } else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let mut parts = rest.trim_start().splitn(3, '.');
        let major: String = parts.next().unwrap_or("").chars().take_while(|c| c.is_ascii_digit()).collect();
        let minor: String = parts.next().unwrap_or("").chars().take_while(|c| c.is_ascii_digit()).collect();
        if major.is_empty() || minor.is_empty() {
            continue;
        }
        return Some((major, minor));
    }
    None
}

/// The .pyc shipped by the installer, only when the marker is valid and was
/// built for the Python this venv runs.
pub fn read_shipped_bytecode(root: &Path) -> Option<Value> {
    let marker: Value = serde_json::from_str(&fs::read_to_string(root.join("bytecode.json")).ok()?).ok()?;
    if marker.get("format").and_then(Value::as_i64) != Some(1) {
        return None;
    }
    if marker.get("invalidation").and_then(Value::as_str) != Some("unchecked-hash") {
        return None;
    }
    let compiled = match marker.get("compiled") {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    };
    if !(compiled.is_finite() && compiled > 0.0) {
        return None;
    }
    let cfg = fs::read_to_string(root.join("venv").join("pyvenv.cfg")).ok()?;
    let (major, minor) = read_pyvenv_version(&cfg)?;
    let cache_tag = marker.get("cacheTag").and_then(Value::as_str)?;
    let expected = format!("cpython-{major}{minor}");
    if cache_tag != expected.as_str() {
        return None;
    }
    Some(json!({ "cacheTag": cache_tag, "compiled": compiled }))
}

/// Is `child` really inside `parent`?
pub fn is_inside(child: &Path, parent: &Path) -> bool {
    let resolve = |p: &Path| -> PathBuf {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            std::env::current_dir().map(|cwd| cwd.join(p)).unwrap_or_else(|_| p.to_path_buf())
        }
    };
    let child = resolve(child);
    let parent = resolve(parent);
    if child == parent {
        return false;
    }
    #[cfg(windows)]
    {
        let child = child.to_string_lossy().to_lowercase();
        let parent = parent.to_string_lossy().to_lowercase();
        if parent.is_empty() {
            return false;
        }
        child.starts_with(&format!("{parent}\\"))
            || (parent.ends_with('\\') && child.starts_with(&parent))
    }
    #[cfg(not(windows))]
    {
        child.starts_with(&parent)
    }
}

/// What was found and what was not, for a human reading a console or an error.
pub fn describe_runtime(paths: &RuntimePaths) -> Value {
    let launch = resolve_launch(paths);
    let server = resolve_server_script(paths);
    let root = find_voice_runtime_root(paths);
    let python_text = launch.python.as_ref().map(|p| p.to_string_lossy().into_owned());
    let mut missing: Vec<String> = Vec::new();
    if python_text.is_none() {
        let checked = lab_venv_candidates(paths.repo_root)
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" | ");
        missing.push(format!(
            "Python (voice-runtime): {}. Run `npm run build:voice-runtime`, or set STONIC_VOICE_PYTHON. In development this was also checked: {checked}",
            launch.problem.as_deref().unwrap_or("bundled venv not found")
        ));
    }
    if server.is_none() {
        missing.push("server.py: stonic-voice/server.py not found.".into());
    }
    // The installer's .pyc only fits the venv of this runtime. In a repo dev
    // run the source can be newer, so never load the shipped unchecked-hash pyc.
    let bytecode = match (paths.packaged, launch.python.as_ref(), launch.venv_python.as_ref(), root.as_deref()) {
        (true, Some(_), Some(venv), Some(root)) if is_inside(venv, root) => read_shipped_bytecode(root),
        _ => None,
    };
    json!({
        "ok": missing.is_empty(),
        "python": python_text,
        "env": &launch.env,
        "launchMode": launch.mode.as_deref(),
        "server": server.as_ref().map(|p| p.to_string_lossy().into_owned()),
        "root": root.as_ref().map(|p| p.to_string_lossy().into_owned()),
        "bytecode": bytecode,
        "missing": missing,
    })
}
