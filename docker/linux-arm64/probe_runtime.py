"""Validate the locked runtime and run all five ONNX OCR language entries.

Executed by the private interpreter from the backend root before serving HTTP.
No emulator, scheduler, configuration writer or update service is started.
"""
import importlib
import json
import os
from pathlib import Path
import sys
from types import SimpleNamespace


MODELS = ("azur_lane", "azur_lane_jp", "cnocr", "jp", "tw")


def _cpu_models():
    module = importlib.import_module("module.ocr.models")
    if not hasattr(module.OCR_MODEL, "config"):
        # The original CnOCR adapter always runs on CPU.
        return module.OCR_MODEL
    # The configurable adapter otherwise follows the bound instance and may
    # choose acceleration. Keep the probe local, CPU-only and account-independent.
    settings = importlib.import_module("module.ocr.settings")
    config = settings.OcrConfig(SimpleNamespace(
        Optimization_OcrBackend="onnxruntime", Optimization_OcrDevice="cpu",
        Optimization_OcrWindowsMlVendorEp=False,
    ))
    return module.OcrModel(config=config)


def _probe_model(name, model, sample, ort):
    # Lazy loading makes the real recognition session available only after inference.
    output = model.atomic_ocr_for_single_line(sample)
    if hasattr(model, "_session"):
        session = model._session
        valid_output = isinstance(output, list) and all(isinstance(char, str) for char in output)
    else:
        # AlOcr -> RapidOCR recognizer -> ONNX engine -> onnxruntime session.
        try:
            session = model.model.text_rec.session.session
        except AttributeError as exc:
            raise RuntimeError("OCR ONNX session unavailable: " + name) from exc
        valid_output = isinstance(output, str)
    if not isinstance(session, ort.InferenceSession):
        raise RuntimeError("OCR ONNX session unavailable: " + name)
    providers = session.get_providers()
    if "CPUExecutionProvider" not in providers:
        raise RuntimeError("OCR CPU provider missing: " + name)
    if not valid_output:
        raise RuntimeError("OCR output has an incompatible type: " + name)
    return {"providers": providers, "inference": "passed"}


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
    models = _cpu_models()
    sample = np.full((32, 96), 255, dtype=np.uint8)
    results = {name: _probe_model(name, getattr(models, name), sample, modules["onnxruntime"])
               for name in MODELS}
    return {"python": sys.version.split()[0], "platform": sys.platform,
            "machine": os.uname().machine if hasattr(os, "uname") else os.environ.get("PROCESSOR_ARCHITECTURE", "unknown"),
            "onnxruntime": modules["onnxruntime"].__version__,
            "opencv": cv2.__version__, "models": results}


if __name__ == "__main__":
    print("[alas-docker] Runtime probe: " + json.dumps(run_probe(), ensure_ascii=False), flush=True)
