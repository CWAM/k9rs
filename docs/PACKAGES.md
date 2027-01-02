# Linux package repositories

> **Not published yet.** `packages.example.invalid` is a placeholder and
> `<FINGERPRINT>` has no value: a maintainer still has to create the signing keys
> and choose the host ([PUBLISHING.md](PUBLISHING.md#10-linux-package-repositories)).

Signed apt, dnf, zypper, pacman and apk repositories for x86_64 and aarch64.
After the set-up below, your normal system upgrade (`apt upgrade`, `dnf upgrade`,
`zypper update`, `pacman -Syu`, `apk upgrade`) updates k9rs. The packages hold
the static musl binary of the GitHub release, its licences, shell completions
and man pages. The repositories keep the last five releases; Arch keeps only the
newest.

apt, dnf, zypper and pacman check the OpenPGP key `k9rs.asc`, whose fingerprint
is `<FINGERPRINT>`. Compare it with this page before you trust the key. apk
checks the RSA key `alpine/k9rs.rsa.pub`.

`cargo xtask pkgrepo verify` runs the commands below as they are written, so a
change here is tested.

## Debian and Ubuntu

<!-- pkgrepo:apt -->
```sh
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://packages.example.invalid/k9rs/k9rs.asc | sudo tee /etc/apt/keyrings/k9rs.asc > /dev/null
echo "deb [signed-by=/etc/apt/keyrings/k9rs.asc] https://packages.example.invalid/k9rs/deb stable main" | sudo tee /etc/apt/sources.list.d/k9rs.list
sudo apt-get update
sudo apt-get install k9rs
```

## Fedora, RHEL and compatible systems

<!-- pkgrepo:dnf -->
```sh
curl -fsSL https://packages.example.invalid/k9rs/rpm/k9rs.repo | sudo tee /etc/yum.repos.d/k9rs.repo
sudo dnf install k9rs
```

## openSUSE

<!-- pkgrepo:zypper -->
```sh
sudo zypper addrepo https://packages.example.invalid/k9rs/rpm/k9rs.repo
sudo zypper install k9rs
```

## Arch Linux

<!-- pkgrepo:pacman -->
```sh
curl -fsSL https://packages.example.invalid/k9rs/k9rs.asc | sudo pacman-key --add -
sudo pacman-key --lsign-key <FINGERPRINT>
printf '[k9rs]\nSigLevel = Required\nServer = https://packages.example.invalid/k9rs/arch/$arch\n' | sudo tee -a /etc/pacman.conf
sudo pacman -Syu k9rs
```

## Alpine

As root:

<!-- pkgrepo:apk -->
```sh
wget -qO /etc/apk/keys/k9rs.rsa.pub https://packages.example.invalid/k9rs/alpine/k9rs.rsa.pub
echo https://packages.example.invalid/k9rs/alpine >> /etc/apk/repositories
apk update
apk add k9rs
```
