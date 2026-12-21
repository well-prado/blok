"""Write a valid brotli stream of stored (uncompressed) meta-blocks: brotli_stored.py <in> <out>.

The standard library has no brotli encoder and the suite must not need one installed. A stream of
stored meta-blocks is real `Content-Encoding: br` (RFC 7932 section 9.2) that every decoder reads;
Caddy serves it as the `.br` sidecar of a static file. Only decoding is checked, never the ratio.
"""

import sys


class Bits:
    def __init__(self):
        self.out, self.acc, self.n = bytearray(), 0, 0

    def put(self, value, width):
        for i in range(width):  # LSB first
            self.acc |= ((value >> i) & 1) << self.n
            self.n += 1
            if self.n == 8:
                self.out.append(self.acc)
                self.acc, self.n = 0, 0

    def align(self):
        if self.n:
            self.out.append(self.acc)
            self.acc, self.n = 0, 0


def encode(data):
    bits = Bits()
    bits.put(0, 1)  # WBITS = 16
    for start in range(0, len(data), 65536):
        block = data[start : start + 65536]
        bits.put(0, 1)  # ISLAST = 0
        bits.put(0, 2)  # MNIBBLES = 4
        bits.put(len(block) - 1, 16)  # MLEN - 1
        bits.put(1, 1)  # ISUNCOMPRESSED
        bits.align()
        bits.out += block
    bits.put(1, 1)  # ISLAST
    bits.put(1, 1)  # ISLASTEMPTY
    bits.align()
    return bytes(bits.out)


if __name__ == "__main__":
    with open(sys.argv[1], "rb") as f:
        payload = f.read()
    with open(sys.argv[2], "wb") as f:
        f.write(encode(payload))
