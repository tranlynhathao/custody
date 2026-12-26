#!/usr/bin/env bash
# A software TPM for tests and the demo: swtpm with an endorsement certificate from a local
# certificate authority made on the spot, standing in for a chip and its maker. Needs swtpm,
# swtpm-tools and tpm2-tools.
#
#   scripts/swtpm.sh DIR PORT      # prints the TCTI; DIR/ca.pem is the "maker's" certificate
set -euo pipefail

dir=$(mkdir -p "$1" && cd "$1" && pwd)
port=$2
mkdir -p "$dir/ca" "$dir/state"

cat > "$dir/swtpm_setup.conf" <<CONF
create_certs_tool = $(command -v swtpm_localca)
create_certs_tool_config = $dir/swtpm-localca.conf
create_certs_tool_options = $dir/swtpm-localca.options
CONF
cat > "$dir/swtpm-localca.conf" <<CONF
statedir = $dir/ca
signingkey = $dir/ca/signkey.pem
issuercert = $dir/ca/issuercert.pem
certserial = $dir/ca/certserial
CONF
printf -- '--platform-manufacturer custody-test\n--platform-version 2.1\n--platform-model swtpm\n' > "$dir/swtpm-localca.options"

swtpm_setup --tpm2 --tpmstate "$dir/state" --config "$dir/swtpm_setup.conf" \
  --createek --create-ek-cert --lock-nvram --overwrite > "$dir/setup.log" 2>&1 || { cat "$dir/setup.log" >&2; exit 1; }
cp "$dir/ca/issuercert.pem" "$dir/ca.pem"

swtpm socket --tpm2 --tpmstate "dir=$dir/state" \
  --server "type=tcp,port=$port" --ctrl "type=tcp,port=$((port + 1))" \
  --flags not-need-init,startup-clear --daemon --pid "file=$dir/pid" > /dev/null
echo "swtpm:port=$port"
