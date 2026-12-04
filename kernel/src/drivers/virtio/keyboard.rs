// drivers/virtio/keyboard.rs - VirtIO input keyboard driver.
//
// Protocol: virtio spec 1.2, §5.8 (Input Device) and §2.7 (Split
// virtqueues), over either transport (`transport.rs`). The keyboard
// presents one virtqueue we use (eventq, index 0). We pre-populate it with
// KEYBOARD_VIRTQUEUE_SIZE write-only descriptors. When the user presses
// a key, the device fills one event buffer and moves the descriptor to the
// used ring. The IRQ handler drains the used ring, translates the event to
// a character, and feeds it to the TTY layer via tty_receive_char().
//
// The device and its interrupt come from the firmware (`drivers::virtio`:
// a devicetree `virtio,mmio` node or a virtio-pci function). For a device
// that is not cache-coherent (decision D14) the driver invalidates the used
// ring and the event it is about to read, and cleans the available ring it
// wrote before the doorbell (`hal::dma`).

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use super::queue::{
    VirtqAvailableRing, VirtqDescriptor, VirtqUsedRing, AVAILABLE_OFFSET, DESCRIPTORS_OFFSET, DESCRIPTOR_FLAG_WRITE,
    DEVICE_AREA_ALIGN, PADDING_BYTES, QUEUE_SIZE as KEYBOARD_VIRTQUEUE_SIZE, USED_OFFSET,
};
use super::transport::{Queue, Transport};
use crate::hal::dma;

const PAGE_SIZE: u64 = 4096;

// virtio-input EV_KEY event type
const EV_KEY: u16 = 1;

// Linux evdev key event values
const KEY_EVENT_UP:     u32 = 0;
const KEY_EVENT_DOWN:   u32 = 1;
const KEY_EVENT_REPEAT: u32 = 2;

// Linux evdev keycodes for modifiers
const KEYCODE_LEFT_SHIFT:  u16 = 42;
const KEYCODE_RIGHT_SHIFT: u16 = 54;
const KEYCODE_CAPS_LOCK:   u16 = 58;
const KEYCODE_LEFT_CTRL:   u16 = 29;
const KEYCODE_RIGHT_CTRL:  u16 = 97;
const KEYCODE_LEFT_ALT:    u16 = 56;
const KEYCODE_RIGHT_ALT:   u16 = 100; // AltGr

// ---------------------------------------------------------------------------
// The queue page (shared pieces in `queue.rs`)
// ---------------------------------------------------------------------------

#[repr(C)]
struct VirtioInputEvent {
    event_type: u16,
    code:       u16,
    value:      u32,
}

/// The event buffers the device fills, on cache lines of their own so that
/// invalidating one never discards bytes the driver wrote.
#[repr(C, align(128))]
struct EventBuffers([VirtioInputEvent; KEYBOARD_VIRTQUEUE_SIZE]);

#[repr(C)]
struct KeyboardVirtqueue {
    descriptor_table: [VirtqDescriptor; KEYBOARD_VIRTQUEUE_SIZE],   // offset 0
    available_ring:   VirtqAvailableRing,                             // offset 256
    alignment_pad:    [u8; PADDING_BYTES],                           // up to 512
    used_ring:        VirtqUsedRing,                                  // offset 512
    event_buffers:    EventBuffers,                                   // next DEVICE_AREA_ALIGN boundary
}

const _: () = {
    assert!(core::mem::offset_of!(KeyboardVirtqueue, descriptor_table) == DESCRIPTORS_OFFSET);
    assert!(core::mem::offset_of!(KeyboardVirtqueue, available_ring) == AVAILABLE_OFFSET);
    assert!(core::mem::offset_of!(KeyboardVirtqueue, used_ring) == USED_OFFSET);
    assert!(core::mem::offset_of!(KeyboardVirtqueue, event_buffers) % DEVICE_AREA_ALIGN == 0);
    assert!(core::mem::size_of::<KeyboardVirtqueue>() <= PAGE_SIZE as usize);
};

// ---------------------------------------------------------------------------
// US QWERTY keymap (minimal; 128 entries indexed by Linux evdev keycode)
// Each entry: (normal, shifted)
// ---------------------------------------------------------------------------

// Maps evdev keycode → (normal_char, shifted_char, ctrl_char_or_0)
// 0 = no mapping.
const KEYMAP_US: [(u8, u8); 128] = {
    let mut map = [(0u8, 0u8); 128];
    // Row 1: number row
    // keycode 1 = ESC
    // 2..=11 = 1..=0
    // 12 = minus, 13 = equals, 14 = backspace, 15 = tab
    // Row 2
    // 16=q 17=w 18=e 19=r 20=t 21=y 22=u 23=i 24=o 25=p
    // 26=[ 27=] 28=enter
    // Row 3
    // 30=a 31=s 32=d 33=f 34=g 35=h 36=j 37=k 38=l
    // 39=; 40=' 41=` 43=\
    // Row 4
    // 44=z 45=x 46=c 47=v 48=b 49=n 50=m
    // 51=, 52=. 53=/
    // Space = 57
    // We build this at const time.
    map[1]  = (0x1b, 0x1b);  // ESC
    map[2]  = (b'1', b'!');
    map[3]  = (b'2', b'@');
    map[4]  = (b'3', b'#');
    map[5]  = (b'4', b'$');
    map[6]  = (b'5', b'%');
    map[7]  = (b'6', b'^');
    map[8]  = (b'7', b'&');
    map[9]  = (b'8', b'*');
    map[10] = (b'9', b'(');
    map[11] = (b'0', b')');
    map[12] = (b'-', b'_');
    map[13] = (b'=', b'+');
    map[14] = (0x08, 0x08); // backspace
    map[15] = (b'\t', b'\t');
    map[16] = (b'q', b'Q');
    map[17] = (b'w', b'W');
    map[18] = (b'e', b'E');
    map[19] = (b'r', b'R');
    map[20] = (b't', b'T');
    map[21] = (b'y', b'Y');
    map[22] = (b'u', b'U');
    map[23] = (b'i', b'I');
    map[24] = (b'o', b'O');
    map[25] = (b'p', b'P');
    map[26] = (b'[', b'{');
    map[27] = (b']', b'}');
    map[28] = (b'\n', b'\n');
    map[30] = (b'a', b'A');
    map[31] = (b's', b'S');
    map[32] = (b'd', b'D');
    map[33] = (b'f', b'F');
    map[34] = (b'g', b'G');
    map[35] = (b'h', b'H');
    map[36] = (b'j', b'J');
    map[37] = (b'k', b'K');
    map[38] = (b'l', b'L');
    map[39] = (b';', b':');
    map[40] = (b'\'', b'"');
    map[41] = (b'`', b'~');
    map[43] = (b'\\', b'|');
    map[44] = (b'z', b'Z');
    map[45] = (b'x', b'X');
    map[46] = (b'c', b'C');
    map[47] = (b'v', b'V');
    map[48] = (b'b', b'B');
    map[49] = (b'n', b'N');
    map[50] = (b'm', b'M');
    map[51] = (b',', b'<');
    map[52] = (b'.', b'>');
    map[53] = (b'/', b'?');
    map[57] = (b' ', b' ');
    map
};

// ---------------------------------------------------------------------------
// Driver state
// ---------------------------------------------------------------------------

struct KeyboardState {
    virtqueue_virt:  u64,
    virtqueue_phys:  u64,
    transport:       Option<Transport>,
    queue:           Option<Queue>,
    last_used_index: u16,
    shift_held:      bool,
    ctrl_held:       bool,
    capslock_active: bool,
    initialized:     bool,
    /// The device's DMA is cache-coherent: no `hal::dma` maintenance.
    coherent:        bool,
}

impl KeyboardState {
    const fn uninit() -> Self {
        Self {
            virtqueue_virt: 0,
            virtqueue_phys: 0,
            transport: None,
            queue: None,
            last_used_index: 0,
            shift_held: false,
            ctrl_held: false,
            capslock_active: false,
            initialized: false,
            coherent: true,
        }
    }
}

struct SyncCell<T>(core::cell::UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

static KEYBOARD_STATE: SyncCell<KeyboardState> = SyncCell(core::cell::UnsafeCell::new(KeyboardState::uninit()));

// ---------------------------------------------------------------------------
// Key event handling
// ---------------------------------------------------------------------------

unsafe fn handle_key_event(state: &mut KeyboardState, keycode: u16, event_value: u32) {
    // Update modifier state on both key-down and key-up.
    match keycode {
        KEYCODE_LEFT_SHIFT | KEYCODE_RIGHT_SHIFT => {
            state.shift_held = event_value != KEY_EVENT_UP;
            return;
        }
        KEYCODE_LEFT_CTRL | KEYCODE_RIGHT_CTRL => {
            state.ctrl_held = event_value != KEY_EVENT_UP;
            return;
        }
        KEYCODE_RIGHT_ALT | KEYCODE_LEFT_ALT => {
            return; // AltGr not handled in this minimal driver
        }
        KEYCODE_CAPS_LOCK => {
            if event_value == KEY_EVENT_DOWN {
                state.capslock_active = !state.capslock_active;
            }
            return;
        }
        _ => {}
    }

    // Only emit on key-down or autorepeat.
    if event_value == KEY_EVENT_UP {
        return;
    }

    // Shift-PgUp / Shift-PgDn scroll bzdisplayd's scrollback. They go to
    // the display server, never to the foreground program (tty.rs,
    // "Display keys").
    if state.shift_held && (keycode == 104 || keycode == 109) {
        crate::drivers::tty::tty_receive_display_key(if keycode == 104 {
            crate::drivers::tty::DISPLAY_KEY_PAGE_UP
        } else {
            crate::drivers::tty::DISPLAY_KEY_PAGE_DOWN
        });
        return;
    }

    // Arrow keys and special keys → the CSI sequences an xterm sends.
    // These keycodes fall outside the ASCII keymap and must be handled
    // separately.
    //
    // Linux evdev keycodes (include/uapi/linux/input-event-codes.h):
    //   103 = KEY_UP,  105 = KEY_LEFT,  106 = KEY_RIGHT,  108 = KEY_DOWN
    //   102 = KEY_HOME, 107 = KEY_END,  111 = KEY_DELETE
    //   104 = KEY_PAGEUP, 109 = KEY_PAGEDOWN
    {
        let sequence: &[u8] = match keycode {
            103 => b"\x1b[A", // Up
            108 => b"\x1b[B", // Down
            106 => b"\x1b[C", // Right
            105 => b"\x1b[D", // Left
            102 => b"\x1b[H", // Home
            107 => b"\x1b[F", // End
            111 => b"\x1b[3~", // Delete
            104 => b"\x1b[5~", // Page Up
            109 => b"\x1b[6~", // Page Down
            _ => b"",
        };
        if !sequence.is_empty() {
            for &byte in sequence {
                crate::drivers::tty::tty_receive_char(byte);
            }
            return;
        }
    }

    let keycode_idx = keycode as usize;
    if keycode_idx >= 128 {
        return;
    }

    let (normal, shifted) = KEYMAP_US[keycode_idx];
    if normal == 0 {
        return;
    }

    let mut character = if state.shift_held { shifted } else { normal };

    // Apply caps lock for ASCII letters.
    if state.capslock_active {
        if character >= b'a' && character <= b'z' {
            character = character - b'a' + b'A';
        } else if character >= b'A' && character <= b'Z' {
            character = character - b'A' + b'a';
        }
    }

    // Ctrl+letter → control code.
    if state.ctrl_held {
        if character >= b'a' && character <= b'z' {
            character = character - b'a' + 1;
        } else if character >= b'A' && character <= b'Z' {
            character = character - b'A' + 1;
        }
    }

    // Deliver to TTY layer.
    crate::drivers::tty::tty_receive_char(character);
}

// ---------------------------------------------------------------------------
// IRQ handler
// ---------------------------------------------------------------------------

unsafe fn keyboard_irq_handler() {
    let state = &mut *KEYBOARD_STATE.0.get();
    if !state.initialized {
        return;
    }
    let (Some(transport), Some(queue)) = (state.transport, state.queue) else { return };

    // Acknowledge the interrupt (virtio-mmio) and learn whether a used
    // buffer is why it was raised.
    if !transport.acknowledge_interrupt() {
        return;
    }

    fence(Ordering::Acquire);

    let vq = state.virtqueue_virt as *mut KeyboardVirtqueue;
    let events_offset = core::mem::offset_of!(KeyboardVirtqueue, event_buffers);
    let event_size = core::mem::size_of::<VirtioInputEvent>();

    loop {
        // The device wrote the used ring: drop the CPU's copy first.
        dma::sync_for_cpu(state.virtqueue_virt as usize + USED_OFFSET, core::mem::size_of::<VirtqUsedRing>(), state.coherent);
        let used_idx = read_volatile(&(*vq).used_ring.idx);
        if state.last_used_index == used_idx {
            break;
        }

        let position = (state.last_used_index as usize) % KEYBOARD_VIRTQUEUE_SIZE;
        let descriptor_index = read_volatile(&(*vq).used_ring.ring[position].identifier) as usize;
        if descriptor_index >= KEYBOARD_VIRTQUEUE_SIZE {
            // A device that returns a descriptor we never offered is
            // broken; skip the entry rather than index outside the page.
            state.last_used_index = state.last_used_index.wrapping_add(1);
            continue;
        }

        // ... and the event it filled.
        dma::sync_for_cpu(
            state.virtqueue_virt as usize + events_offset + descriptor_index * event_size,
            event_size,
            state.coherent,
        );
        let event = &(*vq).event_buffers.0[descriptor_index] as *const VirtioInputEvent;
        let event_type = read_volatile(&(*event).event_type);
        let code       = read_volatile(&(*event).code);
        let value      = read_volatile(&(*event).value);

        if event_type == EV_KEY {
            handle_key_event(state, code, value);
        }

        // Return descriptor to available ring.
        let avail_ring = &mut (*vq).available_ring as *mut VirtqAvailableRing;
        let avail_idx = read_volatile(&(*avail_ring).idx);
        let avail_slot = (avail_idx as usize) % KEYBOARD_VIRTQUEUE_SIZE;
        write_volatile(&mut (*avail_ring).ring[avail_slot], descriptor_index as u16);

        fence(Ordering::Release);
        write_volatile(&mut (*avail_ring).idx, avail_idx.wrapping_add(1));

        state.last_used_index = state.last_used_index.wrapping_add(1);
    }

    // Notify the device that the available ring has new entries: clean it
    // first (it is read by a device that may not snoop our caches).
    dma::sync_for_device(state.virtqueue_virt as usize + AVAILABLE_OFFSET, core::mem::size_of::<VirtqAvailableRing>(), state.coherent);
    fence(Ordering::Release);
    transport.notify(queue);
}

/// Interrupt handler registered with `hal::irq::set_handler`.
fn keyboard_interrupt(_argument: usize) {
    // SAFETY: called from the EL1 IRQ handler, after `keyboard_init`.
    unsafe { keyboard_irq_handler() };
}

// ---------------------------------------------------------------------------
// Initialisation
// ---------------------------------------------------------------------------

pub unsafe fn keyboard_init(hhdm_offset: u64) {
    let state = &mut *KEYBOARD_STATE.0.get();
    *state = KeyboardState::uninit();

    // The first virtio-input device (DeviceID 18).
    let transport = match super::find_device_by_index(super::DEVICE_ID_INPUT, 0) {
        Some(transport) => transport,
        None => {
            crate::drivers::uart::puts("[keyboard] no virtio-input device found\r\n");
            return;
        }
    };
    state.coherent = transport.dma_coherent();

    let fail = |reason: &str| {
        crate::drivers::uart::puts("[keyboard] ");
        crate::drivers::uart::puts(&alloc::format!("{}", transport));
        crate::drivers::uart::puts(": ");
        crate::drivers::uart::puts(reason);
        crate::drivers::uart::puts(": skipped\r\n");
        transport.fail();
    };

    // Interrupt first (on PCI it also enables the function), then reset and
    // feature negotiation: the keyboard wants no optional feature.
    if let Err(reason) = transport.attach_interrupt(keyboard_interrupt, 0) {
        return fail(reason);
    }
    if let Err(reason) = transport.negotiate(0) {
        return fail(reason);
    }

    // Allocate the virtqueue page.
    let queue_phys = crate::memory::with_physical_allocator(|phys| {
        phys.alloc().map(|pa| pa.as_u64())
    });
    let Some(queue_phys) = queue_phys else { return fail("failed to allocate the virtqueue page") };
    let queue_virt = hhdm_offset + queue_phys;
    core::ptr::write_bytes(queue_virt as *mut u8, 0, PAGE_SIZE as usize);
    let free_queue = || {
        crate::memory::with_physical_allocator(|phys| phys.free_page(crate::memory::PhysicalAddress::new(queue_phys)))
    };

    state.virtqueue_phys = queue_phys;
    state.virtqueue_virt = queue_virt;

    // Pre-populate all descriptors. Each points to one event buffer, device-writable.
    let vq = queue_virt as *mut KeyboardVirtqueue;
    let events_offset = core::mem::offset_of!(KeyboardVirtqueue, event_buffers) as u64;

    for i in 0..KEYBOARD_VIRTQUEUE_SIZE {
        let event_phys = queue_phys + events_offset + i as u64 * core::mem::size_of::<VirtioInputEvent>() as u64;

        let desc = &mut (*vq).descriptor_table[i] as *mut VirtqDescriptor;
        write_volatile(&mut (*desc).address, event_phys);
        write_volatile(&mut (*desc).length, core::mem::size_of::<VirtioInputEvent>() as u32);
        write_volatile(&mut (*desc).flags, DESCRIPTOR_FLAG_WRITE);
        write_volatile(&mut (*desc).next, 0);

        let avail_ring = &mut (*vq).available_ring as *mut VirtqAvailableRing;
        write_volatile(&mut (*avail_ring).ring[i], i as u16);
    }

    fence(Ordering::Release);
    let avail_ring = &mut (*vq).available_ring as *mut VirtqAvailableRing;
    write_volatile(&mut (*avail_ring).idx, KEYBOARD_VIRTQUEUE_SIZE as u16);

    // The device will read all of it: make the page visible to it, then
    // give the device the queue.
    dma::sync_for_device(queue_virt as usize, PAGE_SIZE as usize, state.coherent);
    match transport.setup_queue(
        0,
        KEYBOARD_VIRTQUEUE_SIZE as u16,
        queue_phys + DESCRIPTORS_OFFSET as u64,
        queue_phys + AVAILABLE_OFFSET as u64,
        queue_phys + USED_OFFSET as u64,
    ) {
        Ok(queue) => state.queue = Some(queue),
        Err(reason) => {
            free_queue();
            return fail(reason);
        }
    }
    state.transport = Some(transport);
    transport.start();

    // The event buffers were offered before DRIVER_OK; tell the device so
    // it knows the available ring has entries (virtio-mmio devices look at
    // it on a notification).
    transport.notify(state.queue.unwrap());

    state.initialized = true;

    crate::drivers::uart::puts("[keyboard] virtio-input initialized (");
    crate::drivers::uart::puts(&alloc::format!("{}", transport));
    crate::drivers::uart::puts(")\r\n");
}
