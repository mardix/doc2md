#!/bin/sh
# Create .env from .env.example with a freshly generated access key and encryption key (first local setup).
set -eu
cd "$(dirname "$0")/.."
if [ -f .env ]; then
  echo ".env already exists; leaving it unchanged" >&2
  exit 0
fi
access=$(head -c 32 /dev/urandom | base64 | tr -d '/+=\n' | cut -c1-40)
key=$(head -c 32 /dev/urandom | base64 | tr -d '\n')
sed -e "s|^DOC2MD_ACCESS_KEY=.*|DOC2MD_ACCESS_KEY=${access}|" -e "s|^DOC2MD_ENCRYPTION_KEY=.*|DOC2MD_ENCRYPTION_KEY=${key}|" .env.example > .env
chmod 600 .env
echo "wrote .env (access key and encryption key generated)"
