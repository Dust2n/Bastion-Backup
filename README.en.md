<p align="center"><img src="docs/images/bastion.svg" width="72" height="72" alt=""></p>
<h1 align="center">Bastion Backup</h1>
<p align="center"><strong>Self-hosted backup and recovery for Windows and Linux</strong></p>
<p align="center">
  <a href="https://github.com/Dust2n/Bastion-Backup/releases/latest"><img alt="Stable release" src="https://img.shields.io/github/v/release/Dust2n/Bastion-Backup?label=Stable"></a>
  <a href="https://github.com/Dust2n/Bastion-Backup/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/Dust2n/Bastion-Backup/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/Dust2n/Bastion-Backup/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/Dust2n/Bastion-Backup/total?label=Downloads"></a>
</p>
<p align="center">
  <a href="#downloads">Downloads</a> · <a href="#quick-start">Quick start</a> · <a href="wiki.md">Manual (German)</a> · <a href="README.md">Deutsch</a>
</p>

Run Bastion on your own server. Schedule backups, spot missing recovery points and restore individual files or entire machines from one web interface. Agents can take snapshots of running systems using VSS on Windows or LVM and btrfs on Linux.

**Preview** · Anonymized screenshots from a test installation.

[![Dashboard showing agent availability, missing backups and backup history](docs/images/dashboard.png)](docs/images/dashboard.png)

| [Machines and VMs](docs/images/machines.png) | [Jobs and results](docs/images/jobs.png) | [Boot tests and schedules](docs/images/restore.png) |
|---|---|---|
| [![Machines](docs/images/machines.png)](docs/images/machines.png) | [![Jobs](docs/images/jobs.png)](docs/images/jobs.png) | [![Recovery test](docs/images/restore.png)](docs/images/restore.png) |

## Downloads

**[Stable release 0.4.1](https://github.com/Dust2n/Bastion-Backup/releases/tag/v0.4.1)** · [SHA-256](https://github.com/Dust2n/Bastion-Backup/releases/download/v0.4.1/SHA256SUMS.txt)

<p>
  <a href="https://github.com/Dust2n/Bastion-Backup/releases/download/v0.4.1/bastion-server_0.4.1_amd64.deb"><img alt="Debian / Ubuntu AMD64 .deb" src="https://img.shields.io/badge/Debian%20%2F%20Ubuntu-AMD64%20.deb-4259c9?style=for-the-badge"></a>
  <a href="https://github.com/Dust2n/Bastion-Backup/releases/download/v0.4.1/bastion-server_0.4.1_arm64.deb"><img alt="Debian / Ubuntu ARM64 .deb" src="https://img.shields.io/badge/Debian%20%2F%20Ubuntu-ARM64%20.deb-4259c9?style=for-the-badge"></a>
  <a href="https://github.com/Dust2n/Bastion-Backup/releases/download/v0.4.1/BastionServer-Setup-0.4.1.exe"><img alt="Windows x64 Setup" src="https://img.shields.io/badge/Windows-x64%20Setup-087768?style=for-the-badge"></a>
</p>

ZIP · [Linux AMD64](https://github.com/Dust2n/Bastion-Backup/releases/download/v0.4.1/bastion-0.4.1-linux-amd64.zip) · [Linux ARM64](https://github.com/Dust2n/Bastion-Backup/releases/download/v0.4.1/bastion-0.4.1-linux-arm64.zip) · [Windows x64](https://github.com/Dust2n/Bastion-Backup/releases/download/v0.4.1/bastion-0.4.1-windows-amd64.zip)

**[Pre-release for testing 0.4.1+hv14.vm4.boot2](https://github.com/Dust2n/Bastion-Backup/releases/tag/v0.4.1%2Bhv14.vm4.boot2)** · [AMD64 .deb](https://github.com/Dust2n/Bastion-Backup/releases/download/v0.4.1%2Bhv14.vm4.boot2/bastion-server_0.4.1%2Bhv14.vm4.boot2_amd64.deb) · [SHA-256](https://github.com/Dust2n/Bastion-Backup/releases/download/v0.4.1%2Bhv14.vm4.boot2/SHA256SUMS.txt)

## Which version do I need?

| Platform or feature | Stable 0.4.1 | Pre-release |
|---|---|---|
| Windows and Linux | Files and system images | Adds scheduled boot tests for images |
| Hyper-V and Proxmox VE | Agent inside the guest | Adds host-level VM backups and restore to a new VM |
| Hyper-V clusters with S2D | Agent inside the guest | Restore to a highly available VM on a cluster shared volume |
| Web interface | HTTPS with certificate files | Adds PFX and P12 import for a domain certificate |

**Verification** reads and decrypts every backup block and checks its checksum. A **boot test** restores a temporary VM, starts the restored OS without network adapters and waits for a guest response. For system images, the rescue environment first needs DHCP and access to Bastion.

[Restore compatibility matrix (German)](https://github.com/Dust2n/Bastion-Backup/blob/75a2db1a9b9339a840084fb9118feb9e12a13296/docs/WIEDERHERSTELLUNG.md)

## Quick start

**Debian or Ubuntu** · Download the stable DEB for your architecture and its `SHA256SUMS.txt` into the same directory. Run these commands there.

```bash
pkg="bastion-server_0.4.1_$(dpkg --print-architecture).deb"
awk -v file="$pkg" '$2 == file' SHA256SUMS.txt | sha256sum -c - &&
  sudo apt install "./$pkg"
```

**Windows x64** · Run the installer as an administrator. The default data directory is `C:\ProgramData\BastionServer` and the default HTTPS port is `8443`.

### Your first backup

1. Open `https://<server>:8443` and sign in as `admin`. Find the initial password in `initial-admin-password.txt` in the data directory, normally `/var/lib/bastion-server/` on Debian. Change it after signing in.
2. Set the server address used by agents. Configure the [server backup](wiki.md#11-server-sicherung-und-notfall-wiederherstellung-des-servers) and store its password separately.
3. Add storage on a second device. Deploy an agent and assign a backup plan.
4. Run the backup, restore one file to a separate directory and compare it with the original.

## How Bastion works

```mermaid
flowchart LR
  A["Windows · VSS"] -->|HTTPS| B["Bastion Server"]
  C["Linux · LVM / btrfs"] -->|HTTPS| B
  D["Web interface"] -->|HTTPS| B
  B --> E["Encrypted backups"]
  B --> F["SQLite · Plans and history"]
```

Agents initiate connections to the server. Bastion deduplicates blocks within each storage location, compresses them with zstd and encrypts them with AES-256-GCM. Download a single file or restore an entire system using WinPE or Linux rescue media.

## Pre-release roadmap

A Linux image passed the boot test on Proxmox VE in the lab. Two live checks are still pending.

- [ ] Boot a Windows system image and verify that the guest OS responds.
- [ ] Run a scheduled boot test on Hyper-V and verify the heartbeat and removal of the temporary VM.

## Documentation in German

[Manual](wiki.md) · [Recovery](wiki.md#8-wiederherstellung) · [Rescue media](wiki.md#9-rettungssystem-winpe--linux--pxe) · [Limitations](wiki.md#19-grenzen) · [Troubleshooting](wiki.md#18-fehlerbehebung)
