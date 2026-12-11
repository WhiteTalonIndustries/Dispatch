# Mark a glibc version requirement as weak in an ELF64 executable (VER_FLG_WEAK), so older
# glibc accepts the binary when every symbol needing that version is itself weak.
import struct, sys
path, want = sys.argv[1], sys.argv[2].encode()
b = bytearray(open(path, 'rb').read())
shoff, = struct.unpack_from('<Q', b, 0x28)
shentsize, shnum, shstrndx = struct.unpack_from('<HHH', b, 0x3A)
secs = [struct.unpack_from('<IIQQQQIIQQ', b, shoff + i * shentsize) for i in range(shnum)]
strtab = secs[shstrndx]
def name(off): 
    s = strtab[4] + off
    return bytes(b[s:b.index(0, s)])
vr = next(s for s in secs if name(s[0]) == b'.gnu.version_r')
dynstr = secs[vr[6]]  # sh_link
def dstr(off):
    s = dynstr[4] + off
    return bytes(b[s:b.index(0, s)])
off = vr[4]; done = 0
while True:
    ver, cnt, file, aux, nxt = struct.unpack_from('<HHIII', b, off)
    a = off + aux
    for _ in range(cnt):
        h, flags, other, nm, anext = struct.unpack_from('<IHHII', b, a)
        if dstr(nm) == want:
            struct.pack_into('<H', b, a + 4, flags | 2)
            done += 1
        a += anext
    if nxt == 0: break
    off += nxt
open(path, 'wb').write(b)
print(f"{path}: {want.decode()} marked weak in {done} place(s)")
