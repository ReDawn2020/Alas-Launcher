"""Validate the locked runtime and run all five original ONNX OCR models.

Executed by the private interpreter from the backend root before serving HTTP.
No emulator, scheduler, configuration writer or update service is started.
"""
import importlib
import json
import os
from pathlib import Path
import sys


MODELS = ("azur_lane", "azur_lane_jp", "cnocr", "jp", "tw")


def run_probe():
    root = Path.cwd().resolve()
    if str(root) not in sys.path:
        sys.path.insert(0, str(root))
    # Existing adbutils/uiautomator2 depend on this backend compatibility layer.
    importlib.import_module("module.device.pkg_resources")
    modules = {}
    for name in ("uvicorn", "starlette", "numpy", "onnxruntime", "av", "cv2",
                 "scipy", "pandas", "PIL", "adbutils", "uiautomator2", "pydantic",
                 "yaml", "rich", "psutil", "module.api.app"):
        modules[name] = importlib.import_module(name)
    np, cv2, av = modules["numpy"], modules["cv2"], modules["av"]
    pixels = np.arange(12, dtype=np.uint8).reshape(2, 2, 3)
    rgb = cv2.cvtColor(pixels, cv2.COLOR_BGR2RGB)
    frame = av.VideoFrame.from_ndarray(rgb, format="rgb24")
    if not np.array_equal(frame.to_ndarray(format="rgb24"), rgb):
        raise RuntimeError("OpenCV/PyAV image roundtrip failed")
    if int(modules["pydantic"].__version__.split(".")[0]) != 2:
        raise RuntimeError("The current ReDawnUI API requires Pydantic 2")
    models = importlib.import_module("module.ocr.models").OCR_MODEL
    sample = np.full((32, 96), 255, dtype=np.uint8)
    results = {}
    for name in MODELS:
        model = getattr(models, name)
        # This lazily checks the file, original labels and epoch, then executes
        # actual ONNX inference. A mere import of onnxruntime is insufficient.
        characters = model.atomic_ocr_for_single_line(sample)
        providers = model._session.get_providers()
        if "CPUExecutionProvider" not in providers:
            raise RuntimeError("OCR CPU provider missing: " + name)
        if not isinstance(characters, list) or not all(isinstance(char, str) for char in characters):
            raise RuntimeError("OCR output has an incompatible type: " + name)
        results[name] = {"providers": providers, "inference": "passed"}
    return {"python": sys.version.split()[0], "platform": sys.platform,
            "machine": os.uname().machine if hasattr(os, "uname") else os.environ.get("PROCESSOR_ARCHITECTURE", "unknown"),
            "onnxruntime": modules["onnxruntime"].__version__,
            "opencv": cv2.__version__, "models": results}


if __name__ == "__main__":
    print("[alas-docker] Runtime probe: " + json.dumps(run_probe(), ensure_ascii=False), flush=True)
