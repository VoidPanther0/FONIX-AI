// Runs the bundled Tesseract over a screenshot and returns the text.
//
// The tesseract path may be passed in (already resolved by the caller); when it
// is not, it is resolved like the computer runtime resolves it. The OCR is
// purely native: tesseract.exe is spawned with CREATE_NO_WINDOW, never Python.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

use super::computer_runtime::{self, RuntimePaths};

fn tesseract_binary_name() -> &'static str {
    if cfg!(windows) {
        "tesseract.exe"
    } else {
        "tesseract"
    }
}

/// A passed path may be the executable or the folder that holds it.
fn as_executable(path: &Path) -> PathBuf {
    if path.is_dir() {
        path.join(tesseract_binary_name())
    } else {
        path.to_path_buf()
    }
}

fn resolve_tesseract_exe(tesseract: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = tesseract {
        return Some(as_executable(path));
    }
    // Same root the computer runtime uses: resources/ next to the exe (or the
    // repo), then the bundled tesseract folder.
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap_or(Path::new("."));
    let resources = crate::app_main::shared::paths::resources_dir();
    let python_runtime = resources.join("python-runtime");
    let paths = RuntimePaths {
        resources_dir: Some(&resources),
        repo_root,
        python_runtime_root: Some(&python_runtime),
    };
    let root = computer_runtime::find_computer_runtime_root(&paths);
    computer_runtime::resolve_tesseract(&paths)
        .or_else(|| root.map(|root| root.join("tesseract").join(tesseract_binary_name())))
}

/// OCR `image_path` with `tesseract` (or the resolved bundled one).
pub fn ocr_text(image_path: &Path, tesseract: Option<&Path>) -> Value {
    let Some(exe) = resolve_tesseract_exe(tesseract) else {
        return json!({
            "ok": false,
            "error": "tesseract not found (bundle computer-runtime/tesseract or set STONIC_COMPUTER_TESSERACT)",
        });
    };

    let mut command = Command::new(&exe);
    command
        .arg(image_path)
        .arg("stdout")
        .arg("--psm")
        .arg("6")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    match command.output() {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            json!({ "ok": true, "text": text.trim_end() })
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.trim();
            json!({
                "ok": false,
                "error": if detail.is_empty() {
                    format!("tesseract exited with {}", output.status)
                } else {
                    detail.to_string()
                },
            })
        }
        Err(error) => json!({ "ok": false, "error": format!("could not run {}: {error}", exe.display()) }),
    }
}
