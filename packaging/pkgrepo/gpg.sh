# Idea from sofka (https://github.com/nklmilojevic/sofka, scripts/package_repos.py @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.
# Sourced by the signing scripts: load the signing key into a keyring that lives
# and dies with the container, and set fingerprint and key_created.
GNUPGHOME=$(mktemp -d)
export GNUPGHOME
gpg --batch --quiet --import /keys/gpg.asc
listing=$(gpg --batch --with-colons --list-secret-keys)
fingerprint=$(printf '%s\n' "$listing" | awk -F: '$1 == "fpr" { print $10; exit }')
key_created=$(printf '%s\n' "$listing" | awk -F: '$1 == "sec" { print $6; exit }')
[ -n "$fingerprint" ] && [ -n "$key_created" ]

sign() {
    gpg --batch --yes --local-user "$fingerprint" "$@"
}
