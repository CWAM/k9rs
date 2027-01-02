# Idea from sofka (https://github.com/nklmilojevic/sofka, scripts/package_repos.py @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.
# Sign each RPM, write the repodata and sign it. /repo is the tree.
. /scripts/gpg.sh
for directory in /repo/rpm/x86_64 /repo/rpm/aarch64; do
    [ -d "$directory" ] || continue
    for package in "$directory"/*.rpm; do
        # Older releases are signed again on every publish. A fixed signing time
        # gives the same bytes each time, so a cached copy still matches the new
        # metadata. A signature cannot be older than its key.
        signed_at=$(rpm -qp --qf '%{BUILDTIME}' "$package")
        [ "$signed_at" -ge "$key_created" ] || signed_at=$key_created
        rpmsign --addsign \
            --define "_gpg_name $fingerprint" \
            --define "_gpg_sign_cmd_extra_args --faked-system-time ${signed_at}!" \
            "$package" > /dev/null
    done
    createrepo_c --quiet --general-compress-type=gz "$directory"
    sign --armor --detach-sign "$directory/repodata/repomd.xml"
done
