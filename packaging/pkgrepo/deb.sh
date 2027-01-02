# Idea from sofka (https://github.com/nklmilojevic/sofka, scripts/package_repos.py @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.
# Write the apt indexes, the public key and its fingerprint. /repo is the tree.
. /scripts/gpg.sh
cd /repo/deb
architectures=
for pool_arch in amd64 arm64; do
    ls pool/main/k/k9rs/*_"$pool_arch".deb > /dev/null 2>&1 || continue
    index=dists/stable/main/binary-$pool_arch
    mkdir -p "$index"
    apt-ftparchive --arch "$pool_arch" packages pool > "$index/Packages"
    gzip -9nkf "$index/Packages"
    architectures="$architectures $pool_arch"
done
apt-ftparchive \
    -o APT::FTPArchive::Release::Origin=k9rs \
    -o APT::FTPArchive::Release::Label=k9rs \
    -o APT::FTPArchive::Release::Suite=stable \
    -o APT::FTPArchive::Release::Codename=stable \
    -o APT::FTPArchive::Release::Components=main \
    -o "APT::FTPArchive::Release::Architectures=${architectures# }" \
    release dists/stable > /tmp/Release
# InRelease only: a separate Release and Release.gpg can be fetched from two
# different publishes and then fail to verify.
sign --clearsign --output dists/stable/InRelease /tmp/Release
gpg --batch --armor --export "$fingerprint" > /repo/k9rs.asc
printf '%s\n' "$fingerprint" > /repo/k9rs.fingerprint
