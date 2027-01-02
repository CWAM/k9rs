# Idea from sofka (https://github.com/nklmilojevic/sofka, scripts/package_repos.py @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.
# Sign each package and the pacman database. /repo is the tree.
. /scripts/gpg.sh
for directory in /repo/arch/x86_64 /repo/arch/aarch64; do
    [ -d "$directory" ] || continue
    cd "$directory"
    for package in *.pkg.tar.zst; do
        sign --detach-sign "$package"
    done
    repo-add --quiet --sign --key "$fingerprint" --include-sigs k9rs.db.tar.zst ./*.pkg.tar.zst
    # repo-add leaves symlinks, which object storage and static hosts may drop.
    for link in k9rs.db k9rs.db.sig k9rs.files k9rs.files.sig; do
        cp --remove-destination "$(readlink -f "$link")" "$link"
    done
done
