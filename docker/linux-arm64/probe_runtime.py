"""Invoke the runtime check supplied by the selected repository, if present."""
from pathlib import Path
import runpy


if __name__ == "__main__":
    probe = Path.cwd() / "deploy" / "headless" / "probe_runtime.py"
    if probe.is_file():
        runpy.run_path(str(probe), run_name="__main__")
