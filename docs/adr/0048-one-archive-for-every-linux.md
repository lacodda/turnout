# ADR 0048: One archive for every Linux

- Status: accepted
- Date: 2026-12-31

## Context

1.0.0 was built on GitHub's own Ubuntu, needed its glibc and did not start on Debian 12. The Linux builds then moved into the manylinux_2_28 image, which put the floor at glibc 2.28, and a check held every build to it. Alpine and NixOS stayed outside; the image goes out of service with the distribution it is made from; and one more place had to be kept working for two files.

## Decision

1. The archives for Linux are `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`, linked statically: they ask for a kernel and nothing else. CI starts each one on an old Debian, an old Ubuntu, Fedora and Alpine.
2. The Linux jobs lint and test for those targets, so what is tested is what goes out.
3. The same two files also go out under the names of before, `*-unknown-linux-gnu`, until 2.0. 1.9.0 and older look for those names when they update themselves, and `self-update` is a documented command of 1.x: it has to go on working.
4. The installers and `self-update` start what they brought before it takes the place of what is there: a program that does not run on the machine changes nothing on it.
5. These builds take their memory from mimalloc. musl's allocator holds one lock for every thread, and a gateway is all threads: on a Raspberry Pi 4 a request cost it 2.75 ms of processor time against 2.13 ms in the glibc build of 1.9.0, and costs 1.97 ms with mimalloc. The price is some 13 MB of resident memory.

## Consequences

- musl looks names up by itself, in `/etc/hosts` and DNS, without the plugins glibc loads: `.local` names over mDNS and names from a directory service are not found by the archive. `cargo install` builds against the C library of the machine and finds them; the docs say so.
- Building turnout on Linux needs no system library: the keyring speaks to the secret service over D-Bus in Rust.
