#!/bin/sh
# Builds check-all-type.c against the installed Camel and runs it against
# fake-gmail.py; fails the build when Camel drops the "All" folder type.
# Run after evolution-data-server is installed, from the folder holding
# these files.
set -eu

port=11143
work=$(mktemp -d)
cc -o "$work/check-all-type" check-all-type.c $(pkg-config --cflags --libs camel-1.2)
python3 fake-gmail.py "$port" &
server=$!
trap 'kill "$server" 2>/dev/null; rm -rf "$work"' EXIT

# The server is ready once it accepts a connection.
for _ in $(seq 50); do
	if python3 -c "import socket; socket.create_connection(('127.0.0.1', $port), 1)" 2>/dev/null; then
		break
	fi
	sleep 0.1
done

"$work/check-all-type" "$work" "$port"
