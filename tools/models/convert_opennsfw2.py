"""S16: OpenNSFW2 (Yahoo open_nsfw weights, BSD-2; Keras port MIT) → v1 I/O ONNX.
Run with tools/.venv (TensorFlow + tf2onnx):  python -I tools/train/opennsfw2_export.py WEIGHTS.h5 OUT.onnx
SIMPLE preprocessing: 224 RGB 0..255 → BGR − [104,117,123]; output [sfw, nsfw]."""
import sys

import tensorflow as tf
import tf2onnx
import importlib.util
import pathlib
import types

# load only the model definition (the package __init__ pulls in skimage/opencv/gdown)
_pkg = pathlib.Path(tf2onnx.__file__).parents[1] / "opennsfw2"
sys.modules["opennsfw2"] = types.ModuleType("opennsfw2")
sys.modules["opennsfw2"].__path__ = [str(_pkg)]
sys.modules["opennsfw2._download"] = types.ModuleType("opennsfw2._download")
sys.modules["opennsfw2._download"].get_default_weights_path = lambda: ""
sys.modules["opennsfw2._download"].download_weights_to = lambda p: None
from opennsfw2._model import make_open_nsfw_model  # noqa: E402

base = make_open_nsfw_model(weights_path=None)
base.load_weights(sys.argv[1])
spec = (tf.TensorSpec((1, 224, 224, 3), tf.float32, name="input"),)


@tf.function(input_signature=spec)
def f(x):
    x = tf.reverse(x * 255.0, axis=[-1]) - tf.constant([104.0, 117.0, 123.0])
    p = base(x)[:, 1:2]
    z = tf.zeros_like(p)
    return tf.concat([z, z, 1.0 - p, p, z], axis=1)


tf2onnx.convert.from_function(f, input_signature=spec, opset=17, output_path=sys.argv[2])
print("saved", sys.argv[2])
