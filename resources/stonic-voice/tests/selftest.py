"""Post-install check for voice-runtime/venv: every package the engine needs must import."""
import importlib
import sys

MODULES = [
    "pipecat", "anthropic", "claude_agent_sdk", "google.genai", "fastapi", "uvicorn",
    "soundfile", "onnxruntime", "av", "aiortc",
]
failed = []
for name in MODULES:
    try:
        importlib.import_module(name)
    except Exception as exc:  # report all, not just the first
        failed.append(f"{name}: {exc}")
if failed:
    print("selftest FAILED:")
    for line in failed:
        print("  " + line)
    sys.exit(1)
print(f"selftest ok ({len(MODULES)} modules)")
