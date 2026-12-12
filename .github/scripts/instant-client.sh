#!/usr/bin/env bash
set -euo pipefail

cd "$RUNNER_TEMP"
base=https://download.oracle.com/otn_software/linux/instantclient/2326100
for package in basic tools; do
  curl -fsSL --retry 3 "$base/instantclient-$package-linux.x64-23.26.1.0.0.zip" -o "$package.zip"
done
sha256sum --check <<'SUMS'
d6715e404a35b3a538280b78df6f7ee59da83a9d36b596218fd264051db977f3  basic.zip
df8a72531c7bb9b813ad30aab473883cc1a0edb692d65094b828270516d8477d  tools.zip
SUMS

unzip -oq basic.zip
unzip -oq tools.zip
client="$RUNNER_TEMP/instantclient_23_26"
test -f "$client/libclntsh.so"
test -x "$client/exp"
test -x "$client/imp"

# Ubuntu 24.04 ships libaio with the time64 suffix. OCI requests libaio.so.1.
sudo apt-get update -qq
sudo apt-get install -y --no-install-recommends libaio1t64
ln -s /usr/lib/x86_64-linux-gnu/libaio.so.1t64 "$client/libaio.so.1"
echo "OCI_LIB_DIR=$client" >> "$GITHUB_ENV"
echo "LD_LIBRARY_PATH=$client${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" >> "$GITHUB_ENV"
