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

**Screenshots** · The web interface with sample data.

[![Overview with open issues, infrastructure, storage usage and backups of the last 30 days](docs/images/dashboard.png)](docs/images/dashboard.png)

| [Systems and VMs](docs/images/machines.png) | [Activity](docs/images/jobs.png) | [Recovery](docs/images/restore.png) |
|---|---|---|
| [![Systems](docs/images/machines.png)](docs/images/machines.png) | [![Activity](docs/images/jobs.png)](docs/images/jobs.png) | [![Recovery](docs/images/restore.png)](docs/images/restore.png) |

## Downloads

**[Stable release 0.6.0](https://github.com/Dust2n/Bastion-Backup/releases/tag/v0.6.0)** · [SHA-256](https://github.com/Dust2n/Bastion-Backup/releases/download/v0.6.0/SHA256SUMS.txt)

<p>
  <a href="https://github.com/Dust2n/Bastion-Backup/releases/download/v0.6.0/bastion-server_0.6.0_amd64.deb"><img alt="Debian / Ubuntu AMD64 .deb" src="https://img.shields.io/badge/Debian%20%2F%20Ubuntu-AMD64%20.deb-4259c9?style=for-the-badge"></a>
  <a href="https://github.com/Dust2n/Bastion-Backup/releases/download/v0.6.0/bastion-server_0.6.0_arm64.deb"><img alt="Debian / Ubuntu ARM64 .deb" src="https://img.shields.io/badge/Debian%20%2F%20Ubuntu-ARM64%20.deb-4259c9?style=for-the-badge"></a>
  <a href="https://github.com/Dust2n/Bastion-Backup/releases/download/v0.6.0/bastion-0.6.0-windows-amd64.zip"><img alt="Windows x64 ZIP" src="https://img.shields.io/badge/Windows-x64%20ZIP-087768?style=for-the-badge"></a>
</p>

ZIP · [Linux AMD64](https://github.com/Dust2n/Bastion-Backup/releases/download/v0.6.0/bastion-0.6.0-linux-amd64.zip) · [Linux ARM64](https://github.com/Dust2n/Bastion-Backup/releases/download/v0.6.0/bastion-0.6.0-linux-arm64.zip) · [Windows x64](https://github.com/Dust2n/Bastion-Backup/releases/download/v0.6.0/bastion-0.6.0-windows-amd64.zip)

## What Bastion protects

| Platform | Bastion 0.6.0 |
|---|---|
| Windows and Linux | Files and system images, scheduled verification and boot tests for images |
| Hyper-V and Proxmox VE | Agent inside the guest or host-level VM backups, restore to a new VM |
| Hyper-V clusters with S2D | Restore to a highly available VM on a cluster shared volume |
| Web interface | HTTPS with certificate files or PFX/P12 import for a domain certificate |

**Verification** reads and decrypts every backup block and checks its checksum. A **boot test** restores a temporary VM, starts the restored OS without network adapters and waits for a guest response. For system images, the rescue environment first needs DHCP and access to Bastion.

[Restore compatibility matrix (German)](https://github.com/Dust2n/Bastion-Backup/blob/main/docs/WIEDERHERSTELLUNG.md)

## Quick start

**Debian or Ubuntu** · Download the stable DEB for your architecture and its `SHA256SUMS.txt` into the same directory. Run these commands there.

```bash
pkg="bastion-server_0.6.0_$(dpkg --print-architecture).deb"
awk -v file="$pkg" '$2 == file' SHA256SUMS.txt | sha256sum -c - &&
  sudo apt install "./$pkg"
```

**Windows x64** · Extract the ZIP file, for example to `C:\Program Files\Bastion`. Open PowerShell there as an administrator and install the service. Version 0.6.0 has no Windows installer.

```powershell
.\bastion-server.exe -install-service -data C:\ProgramData\BastionServer -listen :8443
```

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

## Pending live checks

Passed in the lab:

- [x] Boot test of a Linux system image on Proxmox VE.
- [x] Scheduled boot test of a Windows system image on Hyper-V, including the guest heartbeat and removal of the temporary VM.
- [x] Bare-metal restore of a Windows Server 2025 image from the WinPE rescue media to a smaller disk (UEFI, Secure Boot, SATA instead of VirtIO, different network card). From 0.5.1 on, registry changes made shortly before the backup are restored as well.
- [x] Rebuilding a lost Bastion server from its server backup.
- [x] SQL Server backed up under write load and restored without errors.
- [x] Network boot (PXE) of the rescue systems with BIOS and UEFI.
- [x] System images of a Hyper-V cluster node and a Proxmox VE host, started as VMs.
- [x] Boot test of a Windows system image on Proxmox VE.

Still pending:

- [ ] Long-term operation over several weeks and restores to physical hardware.

## Documentation in German

[Manual](wiki.md) · [Recovery](wiki.md#8-wiederherstellung) · [Rescue media](wiki.md#9-rettungssystem-winpe--linux--pxe) · [Limitations](wiki.md#19-grenzen) · [Troubleshooting](wiki.md#18-fehlerbehebung)
