# kernel-tailor

Makes a kernel for one machine: it records what the machine uses, trims a full
kernel configuration down to that, checks that nothing needed was lost, and
writes a build file (`linux-native`) that buildbot rebuilds for every
kernel.org release.

```console
$ sudo kernel-tailor scan      # repeat after plugging in the dock, the phone, the printer
$ kernel-tailor config         # writes linux-native/config and config.required
$ kernel-tailor check          # fails, with names, when anything is missing
$ kernel-tailor add --dry-run  # writes linux-native/package.build, prints the buildbot command
$ kernel-tailor add            # sends the directory to buildbot
```

Keep a generic kernel installed beside it, to boot when this one doesn't.

## scan

Reads /proc and /sys and adds to `/var/lib/kernel-tailor/scan.toml` (`--state`):

- the loaded modules, and separately those built outside the kernel (they need
  packages of their own);
- the modalias of every device, looked up in the `modules.alias` and built-in
  aliases of every kernel in /lib/modules, so drivers that could be needed count
  as well as the ones in use;
- the driver bound to each device, built in or not;
- mounted filesystems and those in fstab;
- what the root filesystem stands on: device-mapper, dm-crypt, RAID, the disk
  driver and its controller;
- the CPU (vendor, threads, NUMA nodes, whether it's a virtual machine), EFI, and
  the firmware the loaded modules can use.

Root is only needed to write to /var/lib. Scan with the generic kernel running
or installed: a trimmed one doesn't know the drivers it lacks. Devices no module
claimed are listed under `unmatched`.

`--watch 60` goes on scanning; `contrib/kernel-tailor-scan.toml` is an init-sv
service for it. `--reset` forgets earlier scans.

## config

Starts from `/usr/share/kernel-tailor/generic.config` (`--base`) and turns off
every module that isn't

- in the scan,
- in `data/keep.list`: USB and SATA/NVMe storage, common filesystems and FAT's
  character sets, input devices, USB network adapters and phones, containers and
  firewalls, disk-encryption crypto,
- in `/etc/kernel-tailor/modules.extra`, or `keep` in the settings,
- needed by one of those, by Kconfig's `depends on` and `select`.

Options that are built in stay, except the ones the settings change. The root
filesystem's and boot disk's drivers are built in where Kconfig allows.
Then `make olddefconfig` runs, and the result is checked; what Kconfig dropped is
put back with all it depends on, and if something is still missing the command
fails and names it.

The settings are in `/etc/kernel-tailor.toml`; `contrib/kernel-tailor.toml` lists
them with their defaults. `gcc`, `flex`, `bison` and `pahole` have to be
installed, because Kconfig drops options they can't build. With
`compiler = "clang"` and no clang on this machine, the LTO choice is written in
unchecked and the build fails if it isn't taken.

The kernel source is the latest stable release, fetched to
`~/.cache/kernel-tailor` and checked against the kernel's signing keys
(`gpg --locate-keys torvalds@kernel.org gregkh@kernel.org` gets them), or
`--kernel <version>`, or an unpacked tree with `--source`.

## check

Maps every wanted module to the Kconfig symbols that build it, by reading the
kernel's Makefiles, and fails when none is on; also for options no machine
boots without, and for `NR_CPUS` below the thread count. `drop` can leave out
anything but what the machine boots from. A loaded module the kernel no longer
has fails too, until it's in `ignore`.

The same list goes in `config.required`, and the build file checks it in
`prepare()`, so a later release that loses a driver fails to build instead of
failing to boot.

## Tested

Once so far (2026-12-22): a scan of one machine (Intel Coffee Lake, xfs root), `config`
with the server profile and gcc, and one build of Linux 7.4 with `package-build`. All
407 things the scan asked for were in the result, which has 393 modules and makes a
34 MB package. It took 41 minutes at idle priority beside other builds.

Not tested: booting that kernel, the default compiler and LTO (clang, full), and the
desktop and laptop profiles beyond their configuration. Nor AMD machines, RAID, LVM,
virtual machines, `scan` as root, the service, `add` without `--dry-run`, and this
project's own `packaging/package.build`.

`data/generic.config` started as a distribution's generic x86-64 configuration for
7.3, cleaned by `packaging/generic-config.sh`.

## Building

`cargo build --release`; `cargo test` covers modalias matching, the Kconfig and
Makefile readers, trimming, the settings and the check.

GPL-3.0-or-later.
