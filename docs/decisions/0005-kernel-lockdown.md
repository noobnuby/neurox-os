# 0005. Kernel lockdown

- Status: accepted in part (see Decision); **스펙과 다름** until part B lands (spec §5 says lockdown stays on)
- Date: 2026-11-30

## Facts

- The NixOS 26.05 kernel is built with `SECURITY_LOCKDOWN_LSM = no` and
  `MODULE_SIG = no` (module signing is off because it bakes a random key into
  the build and breaks reproducibility).
- Lockdown in `integrity` mode refuses to load unsigned modules. With
  `MODULE_SIG = no` every module is unsigned, so NixOS would lose every driver
  loaded after boot (network, storage, GPU).
- `CONFIG_STRICT_DEVMEM` and `IO_STRICT_DEVMEM` are already on.
- Already in place without lockdown: `security.protectKernelImage` (no kexec,
  no hibernation image), the agent seccomp filter (no `init_module`,
  `finit_module`, `kexec_*`, `bpf`, `perf_event_open`, `ptrace`, `mount`), and
  agents never reach `/dev/mem` or `/proc/kcore` (their `/dev` and `/proc` are
  bwrap's minimal ones, and they run unprivileged outside their user
  namespace).

## Options

1. **Custom kernel config** (`boot.kernelPatches` with
   `SECURITY_LOCKDOWN_LSM`, `LOCK_DOWN_KERNEL_FORCE_INTEGRITY`, `MODULE_SIG`,
   `MODULE_SIG_FORCE`, a signing key managed outside the Nix store). Full
   spec compliance; every image builds its own kernel (no binary cache, about
   an hour per build) and key management becomes part of `sys update`.
2. **Lockdown without forced module signing**: also a custom kernel, but
   `none` by default and `integrity` switched on late via
   `/sys/kernel/security/lockdown` after all modules are loaded
   (`security.lockKernelModules` does the same for modules alone). Hot-plugged
   hardware needing a new module then fails.
3. **Defer**: keep the current protections (above) until M7, when the image
   pipeline and A/B updates exist. *(current state)*

## Recommendation

Option 3 now, option 1 in M7 together with the image build and update
signing, because both need the same key-management design.

## Decision (2026-12-02, provisional)

The project owner chose option 2, in two parts; it may change later:

- **A, now:** module loading is locked once boot has finished
  (`security.lockKernelModules`, behind the option `neurox.kernel.lockModules`,
  default on). No custom kernel. Drivers not loaded by then (for example a
  new kind of USB device plugged in later) stay unusable until the next boot;
  modules needed later belong in `boot.kernelModules`. Checked by the M0 VM
  test.
- **B, in M7:** the lockdown LSM in `integrity` mode, switched on after
  boot. nixpkgs 26.05 builds its kernel with `SECURITY_LOCKDOWN_LSM = no`
  (checked in `pkgs/os-specific/linux/kernel/common-config.nix`), so this
  needs a self-built kernel; it comes with the M7 image build.
