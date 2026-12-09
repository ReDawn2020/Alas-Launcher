"""Build and import a real CPython extension with the image's native toolchain.

This runs inside the ARM64 image before building PyAV. It deliberately uses
setuptools, as the legacy source distributions do, so missing Conda compiler
aliases or Python headers fail during docker build rather than first startup.
"""
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile


SOURCE = r"""
#include <Python.h>
static PyObject *probe(PyObject *self, PyObject *args) {
    return PyLong_FromLong(6);
}
static PyMethodDef methods[] = {
    {"probe", probe, METH_NOARGS, "Return a known value."},
    {NULL, NULL, 0, NULL}
};
static struct PyModuleDef module = {
    PyModuleDef_HEAD_INIT, "_alas_native_probe", NULL, -1, methods
};
PyMODINIT_FUNC PyInit__alas_native_probe(void) {
    return PyModule_Create(&module);
}
"""
SETUP = """from setuptools import Extension, setup
setup(name='alas-native-probe', version='0',
      ext_modules=[Extension('_alas_native_probe', ['probe.c'])])
"""


def main():
    with tempfile.TemporaryDirectory(prefix="alas-compiler-") as temporary:
        root = Path(temporary)
        (root / "probe.c").write_text(SOURCE, encoding="utf-8")
        (root / "setup.py").write_text(SETUP, encoding="utf-8")
        subprocess.check_call([sys.executable, "setup.py", "build_ext", "--inplace"], cwd=str(root))
        extension = next(root.glob("_alas_native_probe*.so"))
        spec = importlib.util.spec_from_file_location("_alas_native_probe", str(extension))
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        assert module.probe() == 6
    print("Native extension compile/import passed using", os.environ.get("CC", "Python default"))


if __name__ == "__main__":
    main()
