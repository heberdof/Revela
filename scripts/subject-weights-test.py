#!/usr/bin/env python3
"""Tries subject-weights.py on a small file laid out as the authors' one. Python alone is enough."""
import array
import collections
import hashlib
import importlib.util
import io
import os
import pickle
import sys
import tempfile
import types
import unittest
import zipfile

spec = importlib.util.spec_from_file_location("weights", os.path.join(os.path.dirname(os.path.abspath(__file__)), "subject-weights.py"))
weights = importlib.util.module_from_spec(spec)
spec.loader.exec_module(weights)


def _rebuild_tensor_v2(*_):
    """Only its name goes in the file."""


class Table:
    def __init__(self, storage, sizes, steps):
        self.told = (storage, 0, sizes, steps)

    def __reduce__(self):
        return _rebuild_tensor_v2, self.told


class Storage(str):
    pass


class Writer(pickle.Pickler):
    def persistent_id(self, of):
        return ("storage", "FloatStorage", str(of), "cpu", 0) if isinstance(of, Storage) else None


def published(path):
    """Two tables of the network, and one that is left out."""
    # pickle looks the name up where it says it is
    _rebuild_tensor_v2.__module__ = "torch._utils"
    for name in ("torch", "torch._utils"):
        sys.modules[name] = types.ModuleType(name)
    sys.modules["torch._utils"]._rebuild_tensor_v2 = _rebuild_tensor_v2
    tables = collections.OrderedDict([
        ("module.a.weight", Table(Storage("0"), (2, 3), (3, 1))),
        ("a.bias", Table(Storage("1"), (2,), (1,))),
        ("a.num_batches_tracked", Table(Storage("1"), (), ())),
    ])
    said = io.BytesIO()
    Writer(said, 2).dump(tables)
    with zipfile.ZipFile(path, "w") as z:
        z.writestr("net/data.pkl", said.getvalue())
        for i, v in enumerate(([1.0] * 6, [0.5, 2.0])):
            numbers = array.array("f", v)
            if sys.byteorder == "big":
                numbers.byteswap()
            z.writestr(f"net/data/{i}", numbers.tobytes())


WHOLE = b"a.weight half 2 3\na.bias single 2\n\n" + b"\x00\x3c" * 6 + b"\x00\x00\x00\x3f" + b"\x00\x00\x00\x40"


# older ones cannot run the script either, and it says so
@unittest.skipUnless(hasattr(hashlib, "file_digest"), "Python 3.11 or later is needed")
class Making(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = folder.name
        self.original, self.made = (os.path.join(self.folder, n) for n in ("net.pth", "subject.bin"))
        published(self.original)
        with open(self.original, "rb") as f:
            weights.ORIGINAL = hashlib.sha256(f.read()).hexdigest()
        weights.MADE = hashlib.sha256(WHOLE).hexdigest()

    def there(self):
        return sorted(os.listdir(self.folder))

    def had(self):
        with open(self.made, "rb") as f:
            return f.read()

    def test_the_file_is_made_whole(self):
        weights.main(self.original, self.made)
        self.assertEqual(self.had(), WHOLE)
        self.assertEqual(self.there(), ["net.pth", "subject.bin"])

    def test_another_sum_leaves_nothing(self):
        weights.MADE = "0" * 64
        with self.assertRaises(SystemExit) as said:
            weights.main(self.original, self.made)
        self.assertIn("was not made", str(said.exception))
        self.assertEqual(self.there(), ["net.pth"])

    def test_the_file_that_was_there_stays(self):
        with open(self.made, "wb") as f:
            f.write(b"from before")
        weights.MADE = "0" * 64
        with self.assertRaises(SystemExit):
            weights.main(self.original, self.made)
        self.assertEqual(self.had(), b"from before")
        self.assertEqual(self.there(), ["net.pth", "subject.bin"])

    def test_another_original_is_refused(self):
        weights.ORIGINAL = "0" * 64
        with self.assertRaises(SystemExit):
            weights.main(self.original, self.made)
        self.assertEqual(self.there(), ["net.pth"])


if __name__ == "__main__":
    unittest.main()
