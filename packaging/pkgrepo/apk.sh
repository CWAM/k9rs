# Idea from sofka (https://github.com/nklmilojevic/sofka, scripts/package_repos.py @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.
# Index the apk packages and sign each index. /repo is the tree. The packages are
# unsigned: the signed index holds their checksums.
openssl rsa -in /keys/apk.rsa -pubout -out /repo/alpine/k9rs.rsa.pub 2> /dev/null
for directory in /repo/alpine/x86_64 /repo/alpine/aarch64; do
    [ -d "$directory" ] || continue
    cd "$directory"
    apk index --quiet --allow-untrusted --output APKINDEX.tar.gz ./*.apk
    # The public key's file name must match the one users put in /etc/apk/keys.
    abuild-sign -q -k /keys/apk.rsa -p /repo/alpine/k9rs.rsa.pub APKINDEX.tar.gz
done
