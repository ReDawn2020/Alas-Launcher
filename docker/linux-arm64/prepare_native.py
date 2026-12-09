"""Expose only native MXNet/cv2 and MXNet metadata to the clean runtime venv."""
from pathlib import Path
import shutil

site = Path('/opt/alas-python/lib/python3.7/site-packages')
target = Path('/opt/alas-native')
target.mkdir(exist_ok=True)
sources = [site / 'mxnet']
cv2 = site / 'cv2'
if cv2.exists():
    sources.append(cv2)
else:
    sources.extend(site.glob('cv2*.so'))
if len(sources) != 2:
    raise RuntimeError('Expected exactly one native cv2 module')
for source in sources:
    if not source.exists():
        raise RuntimeError('Missing Conda native module: ' + source.name)
    destination = target / source.name
    destination.symlink_to(source, target_is_directory=source.is_dir())
metadata = list(site.glob('mxnet-*.dist-info')) + list(site.glob('mxnet-*.egg-info'))
if len(metadata) != 1:
    raise RuntimeError('Expected exactly one MXNet distribution metadata directory')
source = metadata[0]
if source.is_dir():
    shutil.copytree(str(source), str(target / source.name))
else:
    shutil.copy2(str(source), str(target / source.name))
print('Exposed native MXNet metadata:', source.name)
