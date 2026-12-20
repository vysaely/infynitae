"""A read-only FUSE filesystem holding one file, as an AppImage's mount (/tmp/.mount_<random>) holds its program.
Run by tests/bus.sh: python3 fuse_one.py <file> <mountpoint> serves <file> as <mountpoint>/<its name> until
unmounted (fusermount3 -u). Speaks the kernel's FUSE protocol directly, so the test needs no FUSE library."""

import errno
import os
import socket
import struct
import subprocess
import sys

src, mnt = sys.argv[1], sys.argv[2]
with open(src, "rb") as f:
    data = f.read()
name = os.path.basename(src).encode()
ROOT, FILE = 1, 2

# fusermount3 mounts and hands back the /dev/fuse descriptor over the socket named in _FUSE_COMMFD
ours, theirs = socket.socketpair()
subprocess.run(["fusermount3", "-o", "ro,fsname=ikr-test,subtype=ikr-test", "--", mnt],
               env={**os.environ, "_FUSE_COMMFD": str(theirs.fileno())}, pass_fds=[theirs.fileno()], check=True)
_, fds, _, _ = socket.recv_fds(ours, 1, 1)
fd = fds[0]


def attr(ino):
    # ino, size, blocks, atime, mtime, ctime, their nanoseconds, mode, nlink, uid, gid, rdev, blksize, flags
    mode, size = (0o40555, 0) if ino == ROOT else (0o100555, len(data))
    return struct.pack("<QQQQQQIIIIIIIIII", ino, size, (size + 511) // 512, 0, 0, 0, 0, 0, 0, mode, 1,
                       os.getuid(), os.getgid(), 0, 4096, 0)


while True:
    try:
        req = os.read(fd, 1 << 20)
    except OSError as e:
        if e.errno == errno.ENODEV:  # unmounted
            break
        if e.errno in (errno.EINTR, errno.ENOENT, errno.EAGAIN):
            continue
        raise
    _, op, unique, node = struct.unpack_from("<IIQQ", req)
    body = req[40:]

    def reply(payload=b"", err=0):
        os.write(fd, struct.pack("<IiQ", 16 + len(payload), -err, unique) + payload)

    if op == 26:  # INIT: protocol 7.31, nothing optional
        reply(struct.pack("<IIIIHHIIHHII", 7, 31, struct.unpack_from("<III", body)[2], 0, 0, 0, 65536, 1, 0, 0,
                          0, 0) + bytes(24))
    elif op == 1:  # LOOKUP
        if node == ROOT and body.rstrip(b"\0") == name:
            reply(struct.pack("<QQQQII", FILE, 0, 60, 60, 0, 0) + attr(FILE))
        else:
            reply(err=errno.ENOENT)
    elif op == 3:  # GETATTR
        reply(struct.pack("<QII", 60, 0, 0) + attr(node))
    elif op in (14, 27):  # OPEN, OPENDIR
        reply(struct.pack("<QII", 0, 0, 0))
    elif op == 15:  # READ
        _, offset, size = struct.unpack_from("<QQI", body)
        reply(data[offset:offset + size])
    elif op == 17:  # STATFS (the keyring asks it, as libfuse answers it for an AppImage)
        reply(struct.pack("<QQQQQIII", 0, 0, 0, 0, 0, 4096, 255, 4096) + bytes(28))
    elif op in (18, 25, 28, 29):  # RELEASE, FLUSH, READDIR (empty), RELEASEDIR
        reply()
    elif op in (2, 36, 42):  # FORGET, INTERRUPT, BATCH_FORGET: no reply
        pass
    elif op == 38:  # DESTROY
        reply()
        break
    else:
        reply(err=errno.ENOSYS)
