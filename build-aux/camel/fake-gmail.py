#!/usr/bin/env python3
"""A minimal IMAP server answering folder listings as Gmail does, for
checking which special-use marks Camel passes on. One connection at a time."""

import socket
import sys
import threading

FOLDERS = [
    ("INBOX", r"\HasNoChildren"),
    ("[Gmail]", r"\Noselect \HasChildren"),
    ("[Gmail]/All Mail", r"\HasNoChildren \All"),
    ("[Gmail]/Drafts", r"\HasNoChildren \Drafts"),
    ("[Gmail]/Important", r"\HasNoChildren \Important"),
    ("[Gmail]/Sent Mail", r"\HasNoChildren \Sent"),
    ("[Gmail]/Spam", r"\HasNoChildren \Junk"),
    ("[Gmail]/Starred", r"\HasNoChildren \Flagged"),
    ("[Gmail]/Trash", r"\HasNoChildren \Trash"),
]
CAPS = "IMAP4rev1 UNSELECT IDLE NAMESPACE QUOTA ID XLIST CHILDREN X-GM-EXT-1 UIDPLUS COMPRESS=DEFLATE ENABLE MOVE CONDSTORE ESEARCH UTF8=ACCEPT LIST-EXTENDED LIST-STATUS LITERAL- SPECIAL-USE APPENDLIMIT=35651584"


def serve(conn):
    f = conn.makefile("rwb", buffering=0)

    def out(line):
        f.write(line.encode() + b"\r\n")

    out(f"* OK [CAPABILITY {CAPS}] Gimap ready")
    while True:
        raw = f.readline()
        if not raw:
            return
        line = raw.decode(errors="replace").rstrip("\r\n")
        parts = line.split(" ", 2)
        if len(parts) < 2:
            continue
        tag, cmd = parts[0], parts[1].upper()
        rest = parts[2] if len(parts) > 2 else ""
        if cmd == "UID":
            sub = rest.split(" ", 1)[0].upper()
            out(f"{tag} OK UID {sub} done")
        elif cmd == "CAPABILITY":
            out(f"* CAPABILITY {CAPS}")
            out(f"{tag} OK done")
        elif cmd in ("LOGIN", "AUTHENTICATE"):
            out(f"{tag} OK [CAPABILITY {CAPS}] authenticated")
        elif cmd == "ID":
            out('* ID ("name" "GImap")')
            out(f"{tag} OK done")
        elif cmd == "NAMESPACE":
            out('* NAMESPACE (("" "/")) NIL NIL')
            out(f"{tag} OK done")
        elif cmd in ("LIST", "LSUB", "XLIST"):
            for name, attrs in FOLDERS:
                if cmd == "LSUB" and r"\Noselect" in attrs:
                    continue
                shown = attrs if cmd != "LSUB" else attrs + r" \Subscribed"
                if cmd == "LIST" and "SUBSCRIBED" in rest.upper():
                    shown = attrs + r" \Subscribed"
                out(f'* {cmd} ({shown}) "/" "{name}"')
                if "STATUS" in rest.upper() and r"\Noselect" not in attrs:
                    out(f'* STATUS "{name}" (MESSAGES 0 UNSEEN 0 UIDVALIDITY 1 UIDNEXT 1 HIGHESTMODSEQ 1)')
            out(f"{tag} OK done")
        elif cmd == "STATUS":
            name = rest.split(" (")[0].strip().strip('"')
            out(f'* STATUS "{name}" (MESSAGES 0 UNSEEN 0 UIDVALIDITY 1 UIDNEXT 1 HIGHESTMODSEQ 1)')
            out(f"{tag} OK done")
        elif cmd in ("SELECT", "EXAMINE"):
            out("* FLAGS (\\Answered \\Flagged \\Draft \\Deleted \\Seen)")
            out("* 0 EXISTS")
            out("* OK [UIDVALIDITY 1] UIDs valid")
            out("* OK [UIDNEXT 1] Predicted next UID")
            out("* OK [HIGHESTMODSEQ 1]")
            out(f"{tag} OK [READ-WRITE] selected")
        elif cmd == "IDLE":
            out("+ idling")
            while True:
                more = f.readline()
                if not more or more.strip().upper() == b"DONE":
                    break
            out(f"{tag} OK idle done")
        elif cmd == "LOGOUT":
            out("* BYE")
            out(f"{tag} OK bye")
            return
        else:
            out(f"{tag} OK {cmd} done")


def main():
    port = int(sys.argv[1])
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", port))
    s.listen(8)
    while True:
        conn, _ = s.accept()
        threading.Thread(target=serve, args=(conn,), daemon=True).start()


if __name__ == "__main__":
    main()
