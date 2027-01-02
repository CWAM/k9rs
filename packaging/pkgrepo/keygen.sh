# Throwaway signing keys for `cargo xtask pkgrepo verify`. The real keys are
# made offline by a maintainer (docs/PUBLISHING.md), never by this script.
GNUPGHOME=$(mktemp -d)
export GNUPGHOME
gpg --batch --quiet --pinentry-mode loopback --passphrase '' \
    --quick-gen-key 'k9rs throwaway test key <test@example.invalid>' rsa4096 sign never
gpg --batch --armor --export-secret-keys > /keys/gpg.asc
openssl genrsa -out /keys/apk.rsa 4096 2> /dev/null
chmod 600 /keys/gpg.asc /keys/apk.rsa
