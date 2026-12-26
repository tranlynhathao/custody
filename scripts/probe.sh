set -euxo pipefail
apt-cache policy swtpm tpm2-tools | grep -B1 Installed
w=$(mktemp -d)
export TPM2TOOLS_TCTI=$(bash scripts/swtpm.sh "$w" 2321)
cd "$w"
hex() { xxd -p "$1" | tr -d '\n'; echo; }
tpm2_createek -c ek.ctx -G rsa -u ek.pub; tpm2_flushcontext -t
tpm2_nvreadpublic 0x01c00002 || true
tpm2_nvread -C o 0x01c00002 -o ek.der; openssl x509 -inform der -in ek.der -noout -text | head -60
openssl verify -CAfile ca.pem -partial_chain <(openssl x509 -inform der -in ek.der) || true
tpm2_createprimary -C e -G ecc256:ecdsa-sha256:null -a 'fixedtpm|fixedparent|sensitivedataorigin|userwithauth|restricted|sign' -c ak.ctx; tpm2_flushcontext -t
tpm2_createprimary -C e -G ecc256:ecdsa-sha256:null -a 'fixedtpm|fixedparent|sensitivedataorigin|userwithauth|restricted|sign|noda' -c key.ctx; tpm2_flushcontext -t
tpm2_readpublic -c ak.ctx -o ak.pub -n ak.name; tpm2_flushcontext -t
tpm2_readpublic -c key.ctx -o key.pub -n key.name; tpm2_flushcontext -t
hex ak.pub; hex ak.name; hex key.pub; hex key.name
tpm2_certify -c key.ctx -C ak.ctx -g sha256 -o certify.bin -s certify.sig; tpm2_flushcontext -t
hex certify.bin; hex certify.sig
printf 'hello' | openssl dgst -sha256 -binary > q.bin
tpm2_gettime -c key.ctx -g sha256 -s ecdsa -q "$(xxd -p q.bin | tr -d '\n')" --attestation time.bin -o time.sig; tpm2_flushcontext -t
hex time.bin; hex time.sig
tpm2_readclock
head -c 32 /dev/urandom > secret.bin
tpm2_makecredential -T none -u ek.pub -s secret.bin -n "$(xxd -p ak.name | tr -d '\n')" -o cred.blob || tpm2_makecredential -u ek.pub -s secret.bin -n "$(xxd -p ak.name | tr -d '\n')" -o cred.blob
hex cred.blob
tpm2_startauthsession --policy-session -S s.ctx
tpm2_policysecret -S s.ctx -c e
tpm2_activatecredential -c ak.ctx -C ek.ctx -i cred.blob -o got.bin -P session:s.ctx
tpm2_flushcontext s.ctx; tpm2_flushcontext -t
cmp secret.bin got.bin
kill "$(cat pid)"
