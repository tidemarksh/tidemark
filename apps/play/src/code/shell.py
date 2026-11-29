#!/usr/bin/env python3
# A shell for each TCP connection on port 7000, in a pseudo-terminal, as the user the page asks for: the page's
# editor reaches it through the portal. A line `\0size COLS ROWS\n` from the page resizes the terminal; everything else
# is the terminal's input.
import fcntl
import os
import pty
import pwd
import select
import socket
import struct
import sys
import termios

PORT = 7000
USER = sys.argv[1] if len(sys.argv) > 1 else "dev"


def serve(conn):
    pid, fd = pty.fork()
    if pid == 0:
        user = pwd.getpwnam(USER)
        os.setgid(user.pw_gid)
        os.initgroups(USER, user.pw_gid)
        os.setuid(user.pw_uid)
        os.chdir(user.pw_dir)
        env = {"HOME": user.pw_dir, "USER": USER, "SHELL": user.pw_shell, "TERM": "xterm-256color",
               "PATH": "/usr/local/bin:/usr/bin:/bin", "LANG": "C.UTF-8"}
        os.execve(user.pw_shell, [user.pw_shell, "-l"], env)
    pending = b""
    try:
        while True:
            ready, _, _ = select.select([conn, fd], [], [])
            if fd in ready:
                try:
                    data = os.read(fd, 65536)
                except OSError:
                    break
                if not data:
                    break
                conn.sendall(data)
            if conn in ready:
                data = conn.recv(65536)
                if not data:
                    break
                pending += data
                while b"\0size " in pending:
                    start = pending.index(b"\0size ")
                    end = pending.find(b"\n", start)
                    if end < 0:
                        break
                    if start > 0:
                        os.write(fd, pending[:start])
                    cols, rows = (int(v) for v in pending[start + 6:end].split())
                    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
                    pending = pending[end + 1:]
                if b"\0size " not in pending and pending:
                    os.write(fd, pending)
                    pending = b""
    finally:
        conn.close()
        os.close(fd)
        os.waitpid(pid, 0)


def main():
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("0.0.0.0", PORT))
    server.listen(8)
    while True:
        conn, _ = server.accept()
        if os.fork() == 0:
            server.close()
            os.setsid()
            serve(conn)
            os._exit(0)
        conn.close()
        try:
            while os.waitpid(-1, os.WNOHANG)[0] > 0:
                pass
        except ChildProcessError:
            pass


main()
