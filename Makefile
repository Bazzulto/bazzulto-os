# Bazzulto OS — top-level build system

# ---------------------------------------------------------------------------
# Toolchain
# ---------------------------------------------------------------------------

CARGO        ?= cargo
QEMU         := qemu-system-aarch64
XORRISO      := xorriso
UEFI_FW      := /opt/homebrew/share/qemu/edk2-aarch64-code.fd
ISO          := bazzulto.iso
RELEASE      := bazzulto.qcow2

# ---------------------------------------------------------------------------
# Targets (BSL = Rust userspace workspace)
# ---------------------------------------------------------------------------

BSL_TARGET   := aarch64-unknown-none
BSL_MANIFEST := userspace/Cargo.toml
KERNEL_DIR   := kernel
KERNEL_ELF   := kernel/target/$(BSL_TARGET)/debug/bazzulto
KERNEL_ELF_R := kernel/target/$(BSL_TARGET)/release/bazzulto

# ---------------------------------------------------------------------------
# Userspace binary paths (release build, aarch64-unknown-none)
# ---------------------------------------------------------------------------

BSL_BIN_DIR := userspace/target/$(BSL_TARGET)/release
BSL_SVC_DIR := userspace/config/services
BSL_FONT_DIR := userspace/assets/fonts

# ---------------------------------------------------------------------------
# Auto-discover all userspace binaries — any executable file in BSL_BIN_DIR
# that is not a .d file and has no extension is a binary to install.
#
# Exclusions: fontmanager (internal tool, not a shell command) and the BSL
# test programs, which go to /data/test.
# ---------------------------------------------------------------------------
BSL_TEST_PROGRAMS := bsl_system bsl_io bsl_display bsl_concurrency bsl_diagnostics
BSL_BIN_EXCLUDE := fontmanager $(BSL_TEST_PROGRAMS)

_BSL_ALL_BINS := $(filter-out \
    $(addprefix $(BSL_BIN_DIR)/,$(BSL_BIN_EXCLUDE)), \
    $(shell find $(BSL_BIN_DIR) -maxdepth 1 -type f ! -name '*.*' 2>/dev/null))

# Convert each host path to host_path:/system/bin/<name> mapping.
_BSL_BIN_MAPPINGS := $(foreach bin,$(_BSL_ALL_BINS),$(bin):/system/bin/$(notdir $(bin)))

# Directories to create on the disk image (no files needed, just the directory).
# mkfatimg creates them via "DIR:target_path" mappings.
BSL_DIRS := \
	DIR:/home \
	DIR:/home/user \
	DIR:/home/user/.bin \
	DIR:/home/user/.lib \
	DIR:/system/lib \
	DIR:/system/include \
	DIR:/system/share \
	DIR:/system/config \
	DIR:/system/etc \
	DIR:/system/fonts \
	DIR:/system/fonts/JetBrainsMono \
	DIR:/data \
	DIR:/data/temp \
	DIR:/data/logs \
	DIR:/system/config/policies \
	DIR:/data/test \
	DIR:/dev \
	DIR:/proc \
	DIR:/run \
	DIR:/apps \

# All file mappings for the disk image: host_path:target_path
DISK_FILES := \
	$(_BSL_BIN_MAPPINGS) \
	$(BSL_BIN_DIR)/test:/system/bin/[ \
	$(BSL_FONT_DIR)/JetBrainsMono/JetBrainsMono-Regular.ttf:/system/fonts/JetBrainsMono/JetBrainsMono-Regular.ttf \
	$(BSL_FONT_DIR)/JetBrainsMono/JetBrainsMono-Bold.ttf:/system/fonts/JetBrainsMono/JetBrainsMono-Bold.ttf \
	userspace/config/bzdisplayd.conf:/system/config/bzdisplayd.conf \
	userspace/config/ld-musl-aarch64.path:/system/etc/ld-musl-aarch64.path \
	userspace/config/disk-mounts:/system/config/disk-mounts \
	userspace/config/system_config/passwd:/system/config/passwd \
	userspace/config/system_config/shadow:/system/config/shadow \
	userspace/config/system_config/group:/system/config/group \
	userspace/config/system_config/hostname:/system/config/hostname \
	userspace/config/test_files/root_secret.txt:/data/test/root_secret.txt \
	userspace/config/test_files/public.txt:/data/test/public.txt \
	userspace/config/test_files/script.sh:/data/test/script.sh \
	userspace/config/test_files/pax.tar:/data/test/pax.tar \
	userspace/target/aarch64-unknown-none/release/hello:/data/test/hello \
	userspace/target/aarch64-unknown-none/release/readhome:/data/test/readhome \
	tests/libc/test_hello:/data/test/test_hello \
	tests/libc/test_stdlib:/data/test/test_stdlib \
	tests/libc/test_string:/data/test/test_string \
	tests/libc/test_signal:/data/test/test_signal \
	tests/libc/test_time:/data/test/test_time \
	tests/libc/test_pthread:/data/test/test_pthread \
	tests/libc/test_fpstate:/data/test/test_fpstate \
	tests/libc/test_file:/data/test/test_file \
	tests/libc/test_mprotect:/data/test/test_mprotect \
	tests/libc/test_jobctl:/data/test/test_jobctl \
	tests/libc/test_emptyfg:/data/test/test_emptyfg \
	tests/libc/test_utimensat:/data/test/test_utimensat \
	tests/libc/test_fchdir:/data/test/test_fchdir \
	tests/libc/test_rawsvc:/data/test/test_rawsvc \
	tests/libc/test_usercopy:/data/test/test_usercopy \
	tests/libc/test_fpleak:/data/test/test_fpleak \
	tests/libc/test_process:/data/test/test_process \
	tests/libc/test_memory:/data/test/test_memory \
	tests/libc/test_jitcache:/data/test/test_jitcache \
	tests/libc/test_ipcintr:/data/test/test_ipcintr \
	tests/libc/test_bpmnotty:/data/test/test_bpmnotty \
	tests/libc/test_special:/data/test/test_special \
	tests/libc/test_sync:/data/test/test_sync \
	tests/libc/test_diskwait:/data/test/test_diskwait \
	tests/libc/test_atcalls:/data/test/test_atcalls \
	tests/libc/test_poll:/data/test/test_poll \
	tests/libc/test_fdthreads:/data/test/test_fdthreads \
	tests/libc/test_spawnfd:/data/test/test_spawnfd \
	tests/libc/test_rename2:/data/test/test_rename2 \
	tests/libc/test_statx:/data/test/test_statx \
	tests/dynlink/test_dynamic:/data/test/test_dynamic \
	tests/dynlink/test_dynprocess:/data/test/test_dynprocess \
	tests/dynlink/test_bsl:/data/test/test_bsl \
	tests/dynlink/test_bsl_minimal:/data/test/test_bsl_minimal \
	$(foreach program,$(BSL_TEST_PROGRAMS),$(BSL_BIN_DIR)/$(program):/data/test/$(program))

# ---------------------------------------------------------------------------
# Default: build everything (kernel + disk image)
# ---------------------------------------------------------------------------

.PHONY: all
all: kernel disk disk2

# ---------------------------------------------------------------------------
# BSL — Rust userspace workspace (bzinit, bzctl, bzsh, bzdisplayd, …)
# ---------------------------------------------------------------------------

.PHONY: bsl
bsl: musl-patch
	$(CARGO) build --release --target $(BSL_TARGET) \
	  --manifest-path $(BSL_MANIFEST)

.PHONY: bsl-debug
bsl-debug: musl-patch
	$(CARGO) build --target $(BSL_TARGET) \
	  --manifest-path $(BSL_MANIFEST)

# Build a single crate from the BSL workspace (usage: make bsl-crate CRATE=bzinit)
.PHONY: bsl-crate
bsl-crate: musl-patch
	$(CARGO) build --release --target $(BSL_TARGET) \
	  --manifest-path $(BSL_MANIFEST) -p $(CRATE)

.PHONY: bsl-crate-debug
bsl-crate-debug: musl-patch
	$(CARGO) build --target $(BSL_TARGET) \
	  --manifest-path $(BSL_MANIFEST) -p $(CRATE)

# ---------------------------------------------------------------------------
# Kernel — independent of BSL (no embedded ELFs; reads from disk at runtime)
# ---------------------------------------------------------------------------

.PHONY: kernel
kernel: musl-patch
	cd $(KERNEL_DIR) && $(CARGO) build

.PHONY: kernel-release
kernel-release: musl-patch
	cd $(KERNEL_DIR) && $(CARGO) build --release

# ---------------------------------------------------------------------------
# musl patches — overlay Bazzulto-specific files onto the musl submodule.
#
# musl is a read-only submodule (upstream git.musl-libc.org).  Files that
# must differ from upstream live in userspace/libraries/libc/patches/ and
# mirror the musl source tree layout.  Run `make musl-patch` once after
# cloning, and again whenever patches/ is updated.
# ---------------------------------------------------------------------------

MUSL_DIR      := userspace/libraries/libc/musl
MUSL_SYSROOT  := userspace/libraries/libc/musl-sysroot
PATCHES_DIR   := userspace/libraries/libc/patches/musl

.PHONY: musl-patch
musl-patch:
	@echo "Applying Bazzulto patches to musl submodule..."
	@find $(PATCHES_DIR) -type f | while read src; do \
	    dst=$(MUSL_DIR)/$${src#$(PATCHES_DIR)/}; \
	    mkdir -p $$(dirname $$dst); \
	    cp $$src $$dst; \
	    echo "  patched: $$dst"; \
	done
	@echo "Done."

# ---------------------------------------------------------------------------
# musl libc — shared library and dynamic linker
#
# musl's libc.so IS the dynamic linker — the same binary handles both roles.
# The build also produces libc.a and crt objects as a side effect.
#
# --syslibdir=/system/lib: default library search path embedded in the
#   dynamic linker.  LD_LIBRARY_PATH overrides this at runtime.
#
# The resulting libc.so is installed on disk as ld-bazzulto.so.1.
# ---------------------------------------------------------------------------

.PHONY: musl
musl: musl-patch
	@if [ ! -f $(MUSL_DIR)/config.mak ] || grep -q 'disable-shared' $(MUSL_DIR)/config.mak; then \
	    echo "Configuring musl (shared + dynamic linker)..."; \
	    $(MAKE) -C $(MUSL_DIR) distclean 2>/dev/null; true; \
	    cd $(MUSL_DIR) && ./configure \
	        --target=aarch64-elf \
	        --prefix=$(CURDIR)/$(MUSL_SYSROOT) \
	        --syslibdir=/system/lib \
	        CROSS_COMPILE=aarch64-elf-; \
	fi
	$(MAKE) -C $(MUSL_DIR) -j$$(sysctl -n hw.ncpu 2>/dev/null || echo 4)
	@rm -rf $(MUSL_SYSROOT)
	@mkdir -p $(MUSL_SYSROOT)
	$(MAKE) -C $(MUSL_DIR) install

# ---------------------------------------------------------------------------
# Timezone database — compiled from the IANA source (third_party/tz).
#
# Requires `zic` (available on macOS via Xcode; on Linux via tzdata or libc-bin).
# Compiles POSIX-only zones (no leap-second variants) into third_party/zoneinfo/.
# The resulting binary TZif files are included in disk.img under
# /system/share/zoneinfo/.
# ---------------------------------------------------------------------------

ZIC              := zic
ZONEINFO_SRCDIR  := third_party/tz
ZONEINFO_OUTDIR  := third_party/zoneinfo

# Sentinel file: rebuilt whenever the tz source files change.
ZONEINFO_STAMP   := $(ZONEINFO_OUTDIR)/.built

$(ZONEINFO_STAMP): $(ZONEINFO_SRCDIR)/tzdata.zi
	mkdir -p $(ZONEINFO_OUTDIR)
	$(ZIC) -d $(ZONEINFO_OUTDIR) $(ZONEINFO_SRCDIR)/tzdata.zi
	touch $(ZONEINFO_STAMP)

# tzdata.zi is generated by the tz Makefile from the raw source files.
$(ZONEINFO_SRCDIR)/tzdata.zi: $(ZONEINFO_SRCDIR)/northamerica \
                               $(ZONEINFO_SRCDIR)/europe        \
                               $(ZONEINFO_SRCDIR)/asia          \
                               $(ZONEINFO_SRCDIR)/australasia   \
                               $(ZONEINFO_SRCDIR)/africa        \
                               $(ZONEINFO_SRCDIR)/antarctica    \
                               $(ZONEINFO_SRCDIR)/southamerica  \
                               $(ZONEINFO_SRCDIR)/etcetera      \
                               $(ZONEINFO_SRCDIR)/backward
	$(MAKE) -C $(ZONEINFO_SRCDIR) tzdata.zi

.PHONY: zoneinfo
zoneinfo: $(ZONEINFO_STAMP)

# ---------------------------------------------------------------------------
# libbsl.so.1 — Bazzulto System Library (shared, C ABI)
#
# Built with the cross-compiler as a position-independent shared library.
# Provides Bazzulto-specific APIs (diagnostics, system control) to C/C++
# programs.  Syscalls are routed through the vDSO, same as musl.
# ---------------------------------------------------------------------------

LIBBSL_SRC   := userspace/libraries/libbsl/libbsl.c
LIBBSL_OUT   := userspace/libraries/libbsl/libbsl.so.1
BSL_HEADERS  := include/bazzulto

$(LIBBSL_OUT): $(LIBBSL_SRC) $(BSL_HEADERS)/diagnostics.h
	aarch64-elf-gcc -shared -fPIC -nostdlib -I$(dir $(BSL_HEADERS)) \
	    -Wl,-soname,libbsl.so.1 \
	    -Wl,-z,max-page-size=0x1000 \
	    -o $(LIBBSL_OUT) $(LIBBSL_SRC)

.PHONY: libbsl
libbsl: $(LIBBSL_OUT)

# ---------------------------------------------------------------------------
# C test programs — built against the musl sysroot (run `make musl` first).
# tests/libc are static (linked at the bsl.ld base); tests/dynlink use the
# dynamic linker installed as /system/lib/ld-bazzulto.so.1.
# ---------------------------------------------------------------------------

TEST_CC      := aarch64-elf-gcc -O1 -nostdlib -isystem $(MUSL_SYSROOT)/include -Iinclude \
                -Wl,-z,max-page-size=0x1000
TEST_LIBGCC  := $(shell aarch64-elf-gcc -print-libgcc-file-name 2>/dev/null)
TEST_CRT_PRE := $(MUSL_SYSROOT)/lib/crt1.o $(MUSL_SYSROOT)/lib/crti.o
TEST_CRT_END := $(MUSL_SYSROOT)/lib/crtn.o
LIBC_TESTS   := $(patsubst %.c,%,$(wildcard tests/libc/*.c))
DYN_TESTS    := $(patsubst %.c,%,$(wildcard tests/dynlink/*.c))

# A fresh clone has no sysroot yet: build musl on demand.
$(MUSL_SYSROOT)/lib/libc.a:
	$(MAKE) musl
$(MUSL_SYSROOT)/lib/libc.so: $(MUSL_SYSROOT)/lib/libc.a

tests/libc/%: tests/libc/%.c $(MUSL_SYSROOT)/lib/libc.a userspace/bsl.ld
	$(TEST_CC) -static -T userspace/bsl.ld -o $@ $(TEST_CRT_PRE) $< \
	    $(MUSL_SYSROOT)/lib/libc.a $(TEST_LIBGCC) $(TEST_CRT_END)

tests/dynlink/%: tests/dynlink/%.c $(MUSL_SYSROOT)/lib/libc.so $(LIBBSL_OUT)
	$(TEST_CC) -Wl,-dynamic-linker,/system/lib/ld-bazzulto.so.1 -Wl,-rpath,/system/lib \
	    -o $@ $(TEST_CRT_PRE) $< -L$(MUSL_SYSROOT)/lib -lc \
	    -Luserspace/libraries/libbsl -lbsl $(TEST_LIBGCC) $(TEST_CRT_END)

tests/dynlink/test_dynprocess: tests/libc/test_process.c

.PHONY: tests
tests: $(LIBC_TESTS) $(DYN_TESTS)

# ---------------------------------------------------------------------------
# Disk image — built with the host Rust toolchain, no external tools needed.
# ---------------------------------------------------------------------------

MKFATIMG     := tools/mkfatimg
MKFATIMG_BIN := $(MKFATIMG)/target/release/mkfatimg

$(MKFATIMG_BIN): $(MKFATIMG)/src/main.rs $(MKFATIMG)/Cargo.toml
	$(CARGO) build --release --manifest-path $(MKFATIMG)/Cargo.toml

MKBTRFS      := tools/mkfs_btrfs
MKBTRFS_BIN  := $(MKBTRFS)/target/release/mkfs_btrfs

$(MKBTRFS_BIN): $(MKBTRFS)/src/main.rs $(MKBTRFS)/Cargo.toml
	$(CARGO) build --release --manifest-path $(MKBTRFS)/Cargo.toml

# Root disk — 1 GiB Btrfs volume containing the entire system.
# Btrfs is the default root filesystem from v1.0 onward.
# _BSL_ALL_BINS is expanded when the Makefile is parsed, so the image is
# written by a sub-make that starts after the binaries exist.
.PHONY: disk
disk: bsl libbsl zoneinfo tests $(MKBTRFS_BIN)
	$(MAKE) disk-image

.PHONY: disk-image
disk-image:
	$(MKBTRFS_BIN) disk.img 1024 --label BAZZULTO $(DISK_FILES) $(BSL_DIRS) \
	  TREE:$(BSL_SVC_DIR):/system/config/services \
	  TREE:$(ZONEINFO_OUTDIR):/system/share/zoneinfo \
	  $(MUSL_SYSROOT)/lib/libc.so:/system/lib/ld-bazzulto.so.1 \
	  $(LIBBSL_OUT):/system/lib/libbsl.so.1 \
	  $(MUSL_SYSROOT)/lib/libc.a:/system/lib/libc.a \
	  $(MUSL_SYSROOT)/lib/crt1.o:/system/lib/crt1.o \
	  $(MUSL_SYSROOT)/lib/crti.o:/system/lib/crti.o \
	  $(MUSL_SYSROOT)/lib/crtn.o:/system/lib/crtn.o \
	  TREE:$(MUSL_SYSROOT)/include:/system/include \
	  TREE:$(BSL_HEADERS):/system/include/bazzulto

# Second disk — 2 GiB Btrfs volume, mounted at /home/user by the kernel.
.PHONY: disk2
disk2: $(MKBTRFS_BIN)
	$(MKBTRFS_BIN) disk2.img 2048 --label BZZUTHOME --owner 1000

# Legacy FAT32 disk targets — retained for ESP and backwards compatibility.
# Bytes per sector of the FAT32 root image: 4096 for a disk with 4096-byte
# logical blocks (`make disk-fat32 FAT_SECTOR_SIZE=4096`).
FAT_SECTOR_SIZE ?= 512

.PHONY: disk-fat32
disk-fat32: bsl zoneinfo $(MKFATIMG_BIN)
	$(MKFATIMG_BIN) disk.img 1024 --volume-id BA270001 --sector-size $(FAT_SECTOR_SIZE) $(DISK_FILES) $(BSL_DIRS) \
	  TREE:$(BSL_SVC_DIR):/system/config/services \
	  TREE:$(ZONEINFO_OUTDIR):/system/share/zoneinfo

# ---------------------------------------------------------------------------
# ISO image — UEFI bootable via xorriso (cross-platform: Linux/macOS/Windows)
#
# UEFI firmware boots a CD through an El Torito entry that must be a FAT
# filesystem image, so the contents of esp/ (Limine, limine.conf, the kernel,
# the wallpaper) are packed into one with mkfatimg. The same files also go on
# the ISO filesystem itself, which is where Limine looks for limine.conf and
# the kernel once the firmware has started it. No BIOS/legacy boot.
#
# The ISO carries the bootloader and kernel only: the root filesystem is
# still disk.img, which must be attached to the machine. The kernel has no
# virtio-scsi driver, so the root cannot live on the CD: `make release`
# builds the self-contained disk instead.
# ---------------------------------------------------------------------------

ISO_STAGING   := build/iso
ISO_EFI_IMAGE := $(ISO_STAGING)/efi.img

.PHONY: iso
iso: kernel
	cp $(KERNEL_ELF) esp/bazzulto.elf
	$(MAKE) iso-image

.PHONY: iso-release
iso-release: kernel-release
	cp $(KERNEL_ELF_R) esp/bazzulto.elf
	$(MAKE) iso-image

.PHONY: iso-image
iso-image: $(MKFATIMG_BIN)
	rm -rf $(ISO_STAGING) && mkdir -p $(ISO_STAGING)
	$(MKFATIMG_BIN) $(ISO_EFI_IMAGE) 64 --label BAZZULTO TREE:esp:/
	$(XORRISO) -as mkisofs -V 'BAZZULTO' -e efi.img -no-emul-boot -o $(ISO) $(ISO_STAGING) esp

# ---------------------------------------------------------------------------
# Release image — one GPT disk that boots on its own: an EFI System Partition
# (Limine, limine.conf, release kernel, wallpaper), then disk.img (Btrfs root,
# label BAZZULTO) and disk2.img (Btrfs home, label BZZUTHOME) as partitions.
# The kernel already reads GPT and mounts Btrfs at a partition offset, so a
# single virtio-blk drive is enough; it is shipped as compressed qcow2.
# See docs/releases/1.0.md, "Installing and running".
# ---------------------------------------------------------------------------

RELEASE_STAGING := build/release

.PHONY: release
release: kernel-release disk disk2 $(MKFATIMG_BIN)
	cp $(KERNEL_ELF_R) esp/bazzulto.elf
	rm -rf $(RELEASE_STAGING) && mkdir -p $(RELEASE_STAGING)
	$(MKFATIMG_BIN) $(RELEASE_STAGING)/esp.img 64 --label BAZZULTO TREE:esp:/
	python3 tools/make_gpt_image.py $(RELEASE_STAGING)/bazzulto.img \
	  $(RELEASE_STAGING)/esp.img disk.img disk2.img
	qemu-img convert -c -O qcow2 $(RELEASE_STAGING)/bazzulto.img $(RELEASE)
	shasum -a 256 $(RELEASE) > $(RELEASE).sha256

# ---------------------------------------------------------------------------
# Run in QEMU
# ---------------------------------------------------------------------------

# Shared QEMU flags — peripherals common to all run targets.
#
# The reference configuration is QEMU `virt` booted through ACPI (release
# 1.1 phase P3) with PCIe-only devices: edk2 hands the OS the ACPI tables, and
# the disks and the keyboard are virtio-pci functions (phase P6). QEMU
# describes its virtio-mmio devices to ACPI only in AML, which Bazzulto does
# not read (decision D4), so those exist only on the devicetree path:
# `acpi=off` makes edk2 hand over a devicetree instead (phase P2), and
# QEMU_BUS=mmio swaps the virtio-pci disks and keyboard for virtio-mmio ones.
# The variables below select a configuration of the test matrix
# (`make test-matrix`); the defaults are the reference configuration the full
# suite runs on.
QEMU_MACHINE_OPTIONS ?= virt
# `pci` (virtio 1.x over PCIe, the reference) or `mmio` (legacy virtio-mmio,
# devicetree only).
QEMU_BUS             ?= pci
# The directory QEMU presents as the EFI System Partition (the kernel is
# copied into it); the `noncoherent` configuration boots another one.
ESP_DIR              ?= esp
QEMU_CPU             ?= cortex-a72
QEMU_SMP             ?= 1
QEMU_SCREEN          ?= -device ramfb
# PCIe devices for the enumeration tests (release 1.1 phase P4), on every
# configuration: the host bridge's own function 00:00.0; two root ports, the
# first with a virtio-rng behind it, the second with a PCIe-to-PCI bridge
# and a legacy virtio-rng on the PCI bus behind that (edk2 gives it no I/O
# window, so its I/O BAR stays unassigned and the kernel must skip it); and a
# PCIe expander bridge, a second root bus (64) in the same ECAM window, with
# a root port and a virtio-rng. QEMU adds a virtio-net at 00:01.0 itself.
# Phase P5 adds the two devices that prove a message-signalled interrupt
# reaches the CPU: an edu device (MSI, on its own root port; the kernel
# raises its interrupt on demand) and the virtio-rng above (MSI-X: the kernel
# queues one request and the device fires its vector when it is filled), see
# kernel/src/drivers/pcie/selftest.rs.
QEMU_PCIE := \
	    -device pcie-root-port,id=rp0,bus=pcie.0,chassis=1 \
	    -device virtio-rng-pci,bus=rp0 \
	    -device pcie-root-port,id=rp1,bus=pcie.0,chassis=2 \
	    -device pcie-pci-bridge,id=pcibr0,bus=rp1 \
	    -device virtio-rng-pci,bus=pcibr0,addr=1 \
	    -device pxb-pcie,id=pxb0,bus_nr=64,bus=pcie.0 \
	    -device pcie-root-port,id=rp2,bus=pxb0,chassis=3 \
	    -device virtio-rng-pci,bus=rp2 \
	    -device pcie-root-port,id=rp3,bus=pcie.0,chassis=4 \
	    -device edu,bus=rp3

ifeq ($(QEMU_BUS),mmio)
QEMU_BLK      := virtio-blk-device
QEMU_KEYBOARD := -device virtio-keyboard-device,bus=virtio-mmio-bus.0
else
QEMU_BLK      := virtio-blk-pci,bus=pcie.0
QEMU_KEYBOARD := -device virtio-keyboard-pci,bus=pcie.0
endif

QEMU_MACHINE := \
	    -machine $(QEMU_MACHINE_OPTIONS) \
	    -cpu $(QEMU_CPU) \
	    -smp $(QEMU_SMP) \
	    -m 2G \
	    -bios $(UEFI_FW) \
	    $(QEMU_SCREEN) \
	    $(QEMU_PCIE) \
	    $(QEMU_KEYBOARD) \
	    -monitor none \
	    -serial stdio \
	    -parallel none

# The device the two data disks (root and home) sit on. virtio-blk by
# default; the nvme configurations of `make test-matrix` put them on
# `-device nvme` with the logical block size in NVME_BLOCK_SIZE. Both accept
# `serial` (NVMe requires one per controller).
QEMU_DATA_DEVICE ?= $(QEMU_BLK)

QEMU_COMMON := $(QEMU_MACHINE) \
	    -drive file=disk.img,format=raw,if=none,id=disk0,snapshot=on \
	    -device $(QEMU_DATA_DEVICE),drive=disk0,serial=bzdisk0 \
	    -drive file=disk2.img,format=raw,if=none,id=disk1,snapshot=on \
	    -device $(QEMU_DATA_DEVICE),drive=disk1,serial=bzdisk1

# The ESP drive is attached after the data disks so it gets a higher virtio-mmio
# slot (or PCI device number) and does not shift disk.img / disk2.img away from
# diska / diskb. edk2 sees all virtio-blk devices regardless of slot order, so
# boot still works.
QEMU_BOOT_ESP := -drive file=fat:rw:$(ESP_DIR),format=raw,if=none,id=esp \
	    -device $(QEMU_BLK),drive=esp

# The release image as the only drive.
QEMU_BOOT_RELEASE := \
	    -drive file=$(RELEASE),format=qcow2,if=none,id=disk0,snapshot=on \
	    -device $(QEMU_BLK),drive=disk0

# ISO boot via virtio-scsi (for run-iso / distribution testing).
# Boot the distributable ISO from a virtio-scsi CD-ROM.
QEMU_BOOT_ISO := \
	    -device virtio-scsi-device,id=scsi0 \
	    -drive file=$(ISO),format=raw,if=none,media=cdrom,id=cdrom0 \
	    -device scsi-cd,bus=scsi0.0,drive=cdrom0

# ---------------------------------------------------------------------------
# Daily development targets — boot from esp/ (no xorriso, instant boot).
# ---------------------------------------------------------------------------

.PHONY: run
run: kernel disk disk2
	cp $(KERNEL_ELF) $(ESP_DIR)/bazzulto.elf
	$(QEMU) $(QEMU_COMMON) $(QEMU_BOOT_ESP) -display cocoa

# Boot headless and run the regression suite (shell, libc, dynamic linker).
# The hardware boundary check (no hardware facts in kernel/src) and the
# host unit tests (shell, coreutils, BSL, the devicetree reader on every
# fixture in tests/firmware/) run first; then the full suite on the
# reference configuration, then the boot subset on the rest of the matrix.
.PHONY: test
test: check-hardware-boundary kernel disk disk2
	$(CARGO) test --quiet --manifest-path $(BSL_MANIFEST) -p sh-tests -p coreutils-tests -p accounts-tests -p bzinit-tests -p bzdisplayd-tests -p bsl-tests
	cp $(KERNEL_ELF) $(ESP_DIR)/bazzulto.elf
	python3 tests/run_qemu.py $(QEMU) $(QEMU_COMMON) $(QEMU_BOOT_ESP)
	$(MAKE) test-matrix

# The QEMU configuration matrix (docs/releases/1.1.md, "Testing"): the boot
# subset (CASE_PREFIX=boot:, the "boot:" cases of tests/run_qemu.py: shell
# prompt, keyboard, a file written and read, Ctrl-C, the firmware clock,
# PSCI reboot and power-off) on each configuration besides the reference,
# which is ACPI + PCIe-only virtio devices (phase P6). Booted through ACPI:
#   el2      virtualization=on: firmware at EL2, kernel entered at EL2 with
#            VHE (Cortex-A76 has FEAT_VHE; on an Armv8.0 CPU such as the
#            A72 Limine enters at EL1), EL2 physical timer, PSCI over SMC
#   smp4     four CPUs; the three secondary cores stay off
#   gicv3    gic-version=3: GICv3 redistributors from the MADT, ITS
#   gicv3-v2m  GICv3 with a GICv2m frame instead of the ITS
#   el2-gicv3-smp4  all three at once
#   uart-only  no framebuffer device: the console is the PL011 only
#   noncoherent  the kernel is told `dma=noncoherent` (a second ESP, built by
#            esp-noncoherent): every virtio device gets cache maintenance
#            (hal::dma) as if its firmware had not said it is coherent
#   nvme-512, nvme-4096  root and home on `-device nvme` (release 1.1 phase
#            P7) with a 512 or 4096-byte logical block; the ESP the machine
#            boots from stays virtio-blk. Exports NVME_BLOCK_SIZE, which the
#            "boot: root and home are on the configured disks" case checks
#            in the kernel log
#   nvme-noncoherent  nvme-4096 with `dma=noncoherent`: the NVMe queues, PRP
#            list and data get cache maintenance (hal::dma)
#   virtio-4096  root and home on virtio-blk with a 4096-byte logical block
#            (VIRTIO_BLK_F_BLK_SIZE)
# Booted from a devicetree (`acpi=off`, release 1.1 phase P2):
#   dt-mmio  legacy virtio-mmio disks and keyboard: the path of a machine
#            whose firmware is a devicetree (QEMU_BUS=mmio)
#   dt-gicv3, dt-gicv3-v2m  the PCIe devices through a devicetree host bridge
#            (`msi-map` to the ITS, or the GICv2m frame)
# and, with the machine description as the thing under test, the boot log
# only (tests/run_qemu_boot_log.py): with no data disk the kernel discovers
# the machine, brings up the GIC, timer, console and PSCI, and then refuses
# for lack of a root disk:
#   nodisk-gicv2           QEMU's default: GICv2 + v2m, PSCI over HVC
#   nodisk-gicv3           GICv3 + ITS, redistributors from MADT GICR structures
#   nodisk-gicv3-v2m       GICv3 with a GICv2m frame instead of the ITS
#   nodisk-el2-gicv3-smp4  kernel at EL2: EL2 timer from the GTDT, PSCI over SMC, four GICCs
# Release 1.1 phase P5 (MSI and MSI-X) is checked on all three interrupt
# paths, from both firmware languages: each configuration above says in its
# comment which controller delivers the test devices' interrupts, and the
# kernel's self-test (kernel/src/drivers/pcie/selftest.rs) logs the vector
# that fired and the controller it came through:
#   GICv3 + ITS      gicv3, el2-gicv3-smp4, dt-gicv3, nodisk-gicv3, nodisk-el2-gicv3-smp4
#   GICv3 + GICv2m   gicv3-v2m, dt-gicv3-v2m, nodisk-gicv3-v2m
#   GICv2 + GICv2m   the reference configuration, dt-mmio, nodisk-gicv2
# One configuration alone: `make test-matrix-el2` (and so on).
TEST_MATRIX := el2 smp4 gicv3 gicv3-v2m el2-gicv3-smp4 uart-only noncoherent nvme-512 nvme-4096 nvme-noncoherent virtio-4096 dt-mmio dt-gicv3 dt-gicv3-v2m \
	nodisk-gicv2 nodisk-gicv3 nodisk-gicv3-v2m nodisk-el2-gicv3-smp4

.PHONY: test-matrix $(addprefix test-matrix-,$(TEST_MATRIX))
test-matrix: $(addprefix test-matrix-,$(TEST_MATRIX))

test-matrix-el2:
	$(MAKE) test-boot-subset QEMU_MACHINE_OPTIONS=virt,virtualization=on QEMU_CPU=cortex-a76
test-matrix-smp4:
	$(MAKE) test-boot-subset QEMU_SMP=4
test-matrix-gicv3:
	$(MAKE) test-boot-subset QEMU_MACHINE_OPTIONS=virt,gic-version=3 MSI_VIA=ITS
test-matrix-gicv3-v2m:
	$(MAKE) test-boot-subset QEMU_MACHINE_OPTIONS=virt,gic-version=3,msi=gicv2m MSI_VIA=GICv2m
test-matrix-el2-gicv3-smp4:
	$(MAKE) test-boot-subset QEMU_MACHINE_OPTIONS=virt,virtualization=on,gic-version=3 QEMU_CPU=cortex-a76 QEMU_SMP=4 MSI_VIA=ITS
test-matrix-uart-only:
	$(MAKE) test-boot-subset QEMU_SCREEN=
test-matrix-noncoherent: esp-noncoherent
	$(MAKE) test-boot-subset ESP_DIR=$(ESP_NONCOHERENT)
# NVMe, the two block sizes. QEMU maps the namespace's logical blocks onto
# the bytes of the image file, so the same Btrfs images serve both sizes
# (they hold no partition table and no sector counts).
test-matrix-nvme-512:
	$(MAKE) test-boot-subset QEMU_DATA_DEVICE=nvme,bus=pcie.0,logical_block_size=512,physical_block_size=512 NVME_BLOCK_SIZE=512
test-matrix-nvme-4096:
	$(MAKE) test-boot-subset QEMU_DATA_DEVICE=nvme,bus=pcie.0,logical_block_size=4096,physical_block_size=4096 NVME_BLOCK_SIZE=4096
test-matrix-nvme-noncoherent: esp-noncoherent
	$(MAKE) test-boot-subset ESP_DIR=$(ESP_NONCOHERENT) QEMU_DATA_DEVICE=nvme,bus=pcie.0,logical_block_size=4096,physical_block_size=4096 NVME_BLOCK_SIZE=4096
test-matrix-virtio-4096:
	$(MAKE) test-boot-subset QEMU_DATA_DEVICE=$(QEMU_BLK),logical_block_size=4096,physical_block_size=4096 VIRTIO_BLOCK_SIZE=4096
test-matrix-dt-mmio:
	$(MAKE) test-boot-subset QEMU_MACHINE_OPTIONS=virt,acpi=off QEMU_BUS=mmio
test-matrix-dt-gicv3:
	$(MAKE) test-boot-subset QEMU_MACHINE_OPTIONS=virt,acpi=off,gic-version=3 MSI_VIA=ITS
test-matrix-dt-gicv3-v2m:
	$(MAKE) test-boot-subset QEMU_MACHINE_OPTIONS=virt,acpi=off,gic-version=3,msi=gicv2m MSI_VIA=GICv2m
test-matrix-nodisk-gicv2:
	$(MAKE) test-boot-log QEMU_MACHINE_OPTIONS=virt MSI_VIA=GICv2m \
	    BOOT_LOG_PATTERNS="'Machine \(ACPI.*: 1 CPU' 'GICv2: GICD .*1 MSI frame' 'Console UART \(SPCR\): PL011 at .*INTID 33' 'PSCI: hvc'"
test-matrix-nodisk-gicv3:
	$(MAKE) test-boot-log QEMU_MACHINE_OPTIONS=virt,gic-version=3 MSI_VIA=ITS \
	    BOOT_LOG_PATTERNS="'Machine \(ACPI.*kernel at EL1' 'GICv3: GICD .*from GICR structures.*1 ITS' 'using CNTV' 'Console UART \(SPCR\): PL011 at .*INTID 33' 'PSCI: hvc'"
test-matrix-nodisk-gicv3-v2m:
	$(MAKE) test-boot-log QEMU_MACHINE_OPTIONS=virt,gic-version=3,msi=gicv2m MSI_VIA=GICv2m \
	    BOOT_LOG_PATTERNS="'Machine \(ACPI.*kernel at EL1' 'GICv3: GICD .*0 ITS, 1 MSI frame' 'using CNTV' 'PSCI: hvc'"
test-matrix-nodisk-el2-gicv3-smp4:
	$(MAKE) test-boot-log QEMU_MACHINE_OPTIONS=virt,virtualization=on,gic-version=3 QEMU_CPU=cortex-a76 QEMU_SMP=4 MSI_VIA=ITS \
	    BOOT_LOG_PATTERNS="'Machine \(ACPI.*: 4 CPU.*kernel at EL2' 'GICv3: GICD' 'using CNTHP' 'Console UART \(SPCR\): PL011 at .*INTID 33' 'PSCI: smc'"

# A copy of esp/ whose kernel command line also says `dma=noncoherent`
# (kernel/src/main.rs): the `noncoherent` configuration boots from it.
ESP_NONCOHERENT := build/esp-noncoherent

.PHONY: esp-noncoherent
esp-noncoherent:
	rm -rf $(ESP_NONCOHERENT) && mkdir -p build && cp -R esp $(ESP_NONCOHERENT)
	sed '/cmdline:/ s/$$/ dma=noncoherent/' esp/limine.conf > $(ESP_NONCOHERENT)/limine.conf
	grep -q 'dma=noncoherent' $(ESP_NONCOHERENT)/limine.conf

# The boot subset on the configuration the QEMU_* variables select.
.PHONY: test-boot-subset
test-boot-subset: kernel disk disk2
	cp $(KERNEL_ELF) $(ESP_DIR)/bazzulto.elf
	CASE_PREFIX=boot: python3 tests/run_qemu.py $(QEMU) $(QEMU_COMMON) $(QEMU_BOOT_ESP)

# What PCIe enumeration prints for QEMU_PCIE, in log order: the ECAM window
# from the MCFG, the host bridge, the BARs of a modern virtio-rng (a 32-bit
# and a 64-bit prefetchable one), the legacy device skipped for its
# unassigned I/O BAR, a function behind the expander bridge, the count.
PCIE_LOG_PATTERNS := \
	    'PCIe: segment 0 buses 0-255, ECAM' \
	    '0000:00:00\.0 1b36:0008 class 060000 \(host bridge\)' \
	    '0000:01:00\.0 1af4:1044' \
	    'BAR4 mem64 0x[0-9a-f]+\+0x4000 prefetchable' \
	    '\[pcie\] 0000:03:01\.0: BAR 0 not assigned by firmware: device skipped' \
	    '0000:41:00\.0 1af4:1044' \
	    'PCIe: [0-9]+ function\(s\) usable'

# What the MSI self-test prints once IRQs are on: an MSI from the edu device
# and an MSI-X from the virtio-rng, through the controller MSI_VIA names
# (`ITS` or `GICv2m`, default GICv2m), after the ITS tables line when there
# is an ITS.
MSI_VIA ?= GICv2m
MSI_LOG_PATTERNS := \
	    '\[msi\] self-test: MSI vector of edu [0-9a-f:.]+ fired \(INTID [0-9]+ via $(MSI_VIA)\)' \
	    '\[msi\] self-test: MSI-X vector of virtio-rng [0-9a-f:.]+ fired \(INTID [0-9]+ via $(MSI_VIA)\)'

# The serial log of one boot on the configuration the QEMU_* variables
# select: the configuration's BOOT_LOG_PATTERNS (the discovered machine),
# then what every ACPI boot must show (the GIC up, PSCI answering, PCIe
# enumeration, IRQs on, the MSI self-test, the storage refusal), in that order.
.PHONY: test-boot-log
test-boot-log: kernel
	cp $(KERNEL_ELF) esp/bazzulto.elf
	python3 tests/run_qemu_boot_log.py $(BOOT_LOG_PATTERNS) \
	    'GIC: GICv' 'PSCI: version' $(PCIE_LOG_PATTERNS) 'Exceptions: vectors set, IRQs unmasked' $(MSI_LOG_PATTERNS) \
	    '\[storage\] refused: no disk with a Btrfs volume labelled BAZZULTO on a supported controller' \
	    -- $(QEMU) $(QEMU_MACHINE) $(QEMU_BOOT_ESP)

# Fail when kernel code hardcodes a QEMU virt address or an interrupt
# number, or names a board module (release 1.1 P1, tightened in P2).
.PHONY: check-hardware-boundary
check-hardware-boundary:
	python3 tools/check_hardware_boundary.py

# Only the BSL tests: the host unit tests, then the tests/bsl programs in QEMU.
.PHONY: test-bsl
test-bsl: kernel disk disk2
	$(CARGO) test --quiet --manifest-path $(BSL_MANIFEST) -p bsl-tests
	cp $(KERNEL_ELF) esp/bazzulto.elf
	CASE_PREFIX=bsl: python3 tests/run_qemu.py $(QEMU) $(QEMU_COMMON) $(QEMU_BOOT_ESP)

# The same regression suite, booted from the distributable ISO.
.PHONY: test-iso
test-iso: iso
	python3 tests/run_qemu.py $(QEMU) $(QEMU_COMMON) $(QEMU_BOOT_ISO)

# The same regression suite, booted from the release image alone.
.PHONY: test-release
test-release: release
	python3 tests/run_qemu.py $(QEMU) $(QEMU_MACHINE) $(QEMU_BOOT_RELEASE)

.PHONY: debug-run
debug-run: kernel disk disk2
	cp $(KERNEL_ELF) $(ESP_DIR)/bazzulto.elf
	$(QEMU) $(QEMU_COMMON) $(QEMU_BOOT_ESP) -display none

.PHONY: debug-gdb
debug-gdb: kernel disk disk2
	cp $(KERNEL_ELF) esp/bazzulto.elf
	$(QEMU) $(QEMU_COMMON) $(QEMU_BOOT_ESP) -display none -s -S

.PHONY: run-release
run-release: kernel-release disk disk2
	cp $(KERNEL_ELF_R) esp/bazzulto.elf
	$(QEMU) $(QEMU_COMMON) $(QEMU_BOOT_ESP) -display cocoa

# ---------------------------------------------------------------------------
# ISO distribution targets — build ISO and boot from it.
# ---------------------------------------------------------------------------

.PHONY: run-iso
run-iso: iso disk
	$(QEMU) $(QEMU_COMMON) $(QEMU_BOOT_ISO) -display cocoa

.PHONY: debug-run-iso
debug-run-iso: iso disk
	$(QEMU) $(QEMU_COMMON) $(QEMU_BOOT_ISO) -display none

# ---------------------------------------------------------------------------
# Clean
# ---------------------------------------------------------------------------

.PHONY: clean
clean:
	cd $(KERNEL_DIR) && $(CARGO) clean
	$(CARGO) clean --manifest-path $(BSL_MANIFEST)
	$(CARGO) clean --manifest-path $(MKFATIMG)/Cargo.toml
	$(CARGO) clean --manifest-path $(MKBTRFS)/Cargo.toml
	rm -rf esp/bazzulto.elf disk.img disk2.img $(ISO) $(RELEASE) $(RELEASE).sha256 build
	rm -f $(LIBC_TESTS) $(DYN_TESTS) $(LIBBSL_OUT)
