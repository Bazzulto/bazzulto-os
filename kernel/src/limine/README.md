# Limine boot protocol bindings

Rust definitions of the Limine boot protocol structures the kernel uses.
Limine is the bootloader that loads `bazzulto.elf`, sets up paging, and hands over information about the machine before jumping to the kernel.
The protocol works by request and response: the kernel image contains request objects at known magic IDs; Limine finds them before it starts the kernel and writes a pointer to a response into each one.
This module only declares the layouts and magic IDs (`#[repr(C)]` copies of `limine.h`).
It does not hold the requests themselves (they are statics in `kernel/src/main.rs`) and does not act on the responses.

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md) (HHDM, DTB, framebuffer), and [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md), whose first steps are exactly what this module feeds.
Source of truth: the Limine protocol specification and `limine.h` in the Limine repository.

## Start reading here

1. `kernel/src/main.rs`, the block "Limine requests": the request statics (`HHDM_REQUEST`, `FRAMEBUFFER_REQUEST`, ...) placed with `#[link_section = ".limine_requests"]`, framed by `LIMINE_REQUESTS_START` and `LIMINE_REQUESTS_END` markers.
2. `kernel/linker.ld`: the `.limine_requests_start`, `.limine_requests` and `.limine_requests_end` output sections, kept with `KEEP` so the linker does not drop them.
3. `kernel/src/limine/mod.rs` `HhdmRequest` and `HhdmResponse`: the simplest request/response pair; every other one has the same shape (`id`, `revision`, `response`).
4. `kernel/src/main.rs` `kernel_main`: where each `response` pointer is read, and what happens when it is null.

## Requests the kernel makes

| Request (in `main.rs`) | Struct here | What the kernel does with the response |
|---|---|---|
| `BASE_REVISION` | `base_revision_tag`, `base_revision_supported` | The tag asks for base revision 6; `kernel_main` refuses to boot unless Limine zeroed its third word. |
| `HHDM_REQUEST` | `HhdmRequest` / `HhdmResponse` | `offset` of the Higher Half Direct Map: every physical address is reachable at `offset + phys`. Used for all MMIO. |
| `FRAMEBUFFER_REQUEST` | `FramebufferRequest` / `Framebuffer` | `console::init` and `display::store`, when there is a framebuffer in the RGB 32-bit format (`FRAMEBUFFER_MEMORY_MODEL_RGB`); otherwise the console is the UART only. |
| `MEMMAP_REQUEST` | `MemmapRequest` / `MemmapEntry` | Physical memory allocator (only `MEMMAP_USABLE` ranges are taken) and the memory type of every HHDM mapping (`memory_init`); the ACPI regions where `platform::discover` may read tables. Without it the boot is refused. |
| `KERNEL_ADDRESS_REQUEST` | `KernelAddressRequest` / `KernelAddressResponse` | Physical and virtual base of the kernel image, for the kernel page tables. |
| `BOOTLOADER_INFO_REQUEST` | `BootloaderInfoRequest` / `BootloaderInfoResponse` | Name and version, printed on the console. |
| `DEVICE_TREE_BLOB_REQUEST` | `DeviceTreeBlobRequest` / `DeviceTreeBlobResponse` | HHDM address of the devicetree blob, passed to `hal::platform::discover`, which reads the whole machine from it. |
| `RSDP_REQUEST` | `RsdpRequest` / `RsdpResponse` | The RSDP's HHDM address (base revision 4 and later): an RSDP means ACPI, which wins over the devicetree (`firmware::acpi`). |
| `DATE_AT_BOOT_REQUEST` | `DateAtBootRequest` / `DateAtBootResponse` | The UNIX time at boot, the start of the wall clock (`platform::init`). |
| `KERNEL_FILE_REQUEST` | `KernelFileRequest` / `LimineFile` | The `cmdline` string; `root=` selects the root partition. |

`cmdline` comes from the boot entry in `esp/limine.conf`.

## Who calls it, and what it calls

- Callers: `kernel/src/main.rs` (request statics and `kernel_main`).
- Callees: none. Limine itself writes the `response` fields before `_start` (`kernel/src/arch/arm64/boot/start.S`) runs.

## Contracts

- **Base revision 6.** The kernel is written for its entry state: EL1, or EL2 with VHE; `CPACR_EL1` = 0 (FP/SIMD enabled by `start.S`); the HHDM maps only usable, bootloader-reclaimable, executable, framebuffer, ACPI and reserved-mapped regions, so device registers must be mapped by the kernel; `MAIR_EL1.Attr1` is the framebuffer's memory type (PROTOCOL.md "Base Revision Changes Summary").

- **Requests live in a writable section.** Limine writes the `response` pointer, so the statics are `static mut`; a `static` could be placed in read-only memory.
- **Responses are read-only after entry.**
- **No MP request.** The Limine MP feature starts every core and parks it in bootloader memory; secondary cores must stay off as the firmware handed them over (Arm BBR DEN0044 §5, release 1.1 decision D10).
- **Check every `response` for null.** Limine leaves it null when it does not support a request; `kernel_main` checks before dereferencing.
- **Layouts must match `limine.h` byte for byte.** Every struct is `#[repr(C)]`; adding a field anywhere but the end breaks the protocol.

## Files

| File | Role |
|---|---|
| `mod.rs` | Magic IDs, request and response structs, memory map entry types. |

## Limitations

- Limitation: none of the protocol's own; the bootloader binary is Limine 12.11.3 (`esp/EFI/BOOT/BOOTAA64.EFI`, from the release's `limine-binary.tar.xz`), which supports only base revision 6 on AArch64.
- Limitation: the `root=` comment in `esp/limine.conf` describes a FAT32 volume serial number (`root=UUID=BA27-0001`); with a Btrfs root, `kernel_main` treats any `UUID=` as "use the label `BAZZULTO`".
