#!/bin/sh
# Uninstall dnsvia: back to system DNS first, then remove the binary.
# Profiles are kept unless you pass --purge.
set -eu
cd "$(dirname "$0")"

if [ -x /usr/local/bin/dnsvia ]; then
    exec sudo /usr/local/bin/dnsvia uninstall "$@"
fi
if [ -x ./dnsvia ]; then
    exec sudo ./dnsvia uninstall "$@"
fi
echo "dnsvia is not installed. Profiles, if any, are in /etc/dnsvia."
