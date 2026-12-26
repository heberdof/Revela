#!/usr/bin/env python3
"""Makes subject.bin, the file the Subject mask is computed from, out of the one its authors published.

    subject-weights.py <the authors' .pth> <where to write subject.bin>

data/masks/subject/LICENSE says where that file comes from. Python alone (3.11 or later) is enough: nothing to install.

What comes out: one line of text for each table of numbers (its name, "half" or "single", its sizes), an empty
line, and then the numbers themselves, in the order of the lines, little endian. Tables of two dimensions or more
are rounded to half precision; the lists stay as they were published.
"""
import array
import collections
import hashlib
import math
import os
import pickle
import struct
import sys
import zipfile

ORIGINAL = "6a1e050c6ec2697e5ed268455df544782b023acf8643ab771250979094875ab1"
# of what this makes
MADE = "b9dca8bf46b46fe756f7d7e001ca2af348ef1ecced034ab0b411e3046d070a83"
# used only in training, or worked out again by the program
LEFT_OUT = ("decoder.conv_ms_spvn_", "decoder.gdt_convs_pred_")
LEFT_OUT_ENDS = (".num_batches_tracked", ".relative_position_index")


class Tables(pickle.Unpickler):
    """The names and places of the tables; anything else the file asks for is refused."""

    def persistent_load(self, of):
        return of[2]

    def find_class(self, module, name):
        if (module, name) == ("collections", "OrderedDict"):
            return collections.OrderedDict
        if (module, name) == ("torch._utils", "_rebuild_tensor_v2"):
            return lambda storage, start, sizes, steps, *_: (storage, start, sizes, steps)
        if module == "torch" and name in ("FloatStorage", "LongStorage"):
            return name
        raise pickle.UnpicklingError(f"{module}.{name}")


def main(original, made):
    with open(original, "rb") as f:
        if hashlib.file_digest(f, "sha256").hexdigest() != ORIGINAL:
            sys.exit(f"{original}: not the file this was written for")
    lines, numbers = [], []
    with zipfile.ZipFile(original) as z:
        top = next(n for n in z.namelist() if n.endswith("/data.pkl")).removesuffix("data.pkl")
        with z.open(top + "data.pkl") as f:
            tables = Tables(f).load()
        for name, (storage, start, sizes, steps) in tables.items():
            name = name.removeprefix("module.").removeprefix("_orig_mod.")
            if name.startswith(LEFT_OUT) or name.endswith(LEFT_OUT_ENDS):
                continue
            count = math.prod(sizes)
            if list(steps) != [math.prod(sizes[i + 1:]) for i in range(len(sizes))]:
                sys.exit(f"{name}: not laid out row by row")
            raw = z.read(f"{top}data/{storage}")[start * 4:(start + count) * 4]
            half = len(sizes) > 1
            if half:
                values = array.array("f", raw)
                if sys.byteorder == "big":
                    values.byteswap()
                raw = struct.pack(f"<{count}e", *values)
            lines.append(" ".join([name, "half" if half else "single", *map(str, sizes)]))
            numbers.append(raw)
    # written whole under another name, and named only once it is what the program expects
    part = made + ".part"
    try:
        with open(part, "wb") as f:
            f.write(("\n".join(lines) + "\n\n").encode())
            f.writelines(numbers)
        with open(part, "rb") as f:
            sum = hashlib.file_digest(f, "sha256").hexdigest()
        if sum != MADE:
            sys.exit(f"{made} was not made: its sha256 would be {sum}, and not {MADE}")
        os.replace(part, made)
    finally:
        if os.path.exists(part):
            os.remove(part)
    print(made, os.path.getsize(made), "bytes, sha256", sum)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
