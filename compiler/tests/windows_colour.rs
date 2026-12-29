//! Colour on a real Windows console. A pipe is not a console, so `pelago check` runs under a pseudo
//! console here: its colour codes must arrive as colour, not as text on the screen, which is what a
//! console without virtual terminal processing would show.

#![cfg(windows)]

use std::ffi::c_void;
use std::io::Read;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

type Handle = *mut c_void;

#[repr(C)]
struct Coord {
    x: i16,
    y: i16,
}

#[repr(C)]
struct StartupInfo {
    cb: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: u32,
    y: u32,
    x_size: u32,
    y_size: u32,
    x_chars: u32,
    y_chars: u32,
    fill: u32,
    flags: u32,
    show: u16,
    reserved_size: u16,
    reserved_bytes: *mut u8,
    input: Handle,
    output: Handle,
    error: Handle,
    attributes: *mut c_void,
}

#[repr(C)]
struct ProcessInfo {
    process: Handle,
    thread: Handle,
    process_id: u32,
    thread_id: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreatePipe(read: *mut Handle, write: *mut Handle, security: *const c_void, size: u32)
        -> i32;
    fn CreatePseudoConsole(
        size: Coord,
        input: Handle,
        output: Handle,
        flags: u32,
        console: *mut Handle,
    ) -> i32;
    fn ClosePseudoConsole(console: Handle);
    fn InitializeProcThreadAttributeList(
        list: *mut c_void,
        count: u32,
        flags: u32,
        size: *mut usize,
    ) -> i32;
    fn UpdateProcThreadAttribute(
        list: *mut c_void,
        flags: u32,
        attribute: usize,
        value: *const c_void,
        size: usize,
        previous: *mut c_void,
        returned: *mut usize,
    ) -> i32;
    fn CreateProcessW(
        application: *const u16,
        command: *mut u16,
        process_security: *const c_void,
        thread_security: *const c_void,
        inherit: i32,
        flags: u32,
        environment: *const c_void,
        directory: *const u16,
        startup: *const StartupInfo,
        process: *mut ProcessInfo,
    ) -> i32;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
}

const PSEUDOCONSOLE: usize = 0x0002_0016;
const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
const USE_STD_HANDLES: u32 = 0x100;

fn pipe() -> (OwnedHandle, OwnedHandle) {
    let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: both outputs are valid, and the handles are owned from here on.
    unsafe {
        assert_ne!(CreatePipe(&mut read, &mut write, std::ptr::null(), 0), 0);
        (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        )
    }
}

/// Everything the screen of a pseudo console is sent while `command` runs on it.
fn on_a_console(command: &str) -> String {
    let (input_read, _input_write) = pipe();
    let (output_read, output_write) = pipe();
    let mut console = std::ptr::null_mut();
    // SAFETY: the structures are laid out as Windows declares them, and every pointer passed
    // outlives the call that takes it.
    unsafe {
        let size = Coord { x: 200, y: 50 };
        let made = CreatePseudoConsole(
            size,
            input_read.as_raw_handle(),
            output_write.as_raw_handle(),
            0,
            &mut console,
        );
        assert_eq!(made, 0, "CreatePseudoConsole");
        let mut bytes = 0;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut bytes);
        let mut list = vec![0usize; bytes.div_ceil(std::mem::size_of::<usize>())];
        let list = list.as_mut_ptr().cast::<c_void>();
        assert_ne!(InitializeProcThreadAttributeList(list, 1, 0, &mut bytes), 0);
        assert_ne!(
            UpdateProcThreadAttribute(
                list,
                0,
                PSEUDOCONSOLE,
                console,
                std::mem::size_of::<Handle>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ),
            0
        );
        let mut startup: StartupInfo = std::mem::zeroed();
        startup.cb = std::mem::size_of::<StartupInfo>() as u32;
        // No handles of the test's own: the child must use the console's.
        startup.flags = USE_STD_HANDLES;
        startup.attributes = list;
        let mut process: ProcessInfo = std::mem::zeroed();
        let mut command: Vec<u16> = command.encode_utf16().chain([0]).collect();
        let started = CreateProcessW(
            std::ptr::null(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut process,
        );
        assert_ne!(started, 0, "CreateProcessW");
        let _thread = OwnedHandle::from_raw_handle(process.thread);
        let child = OwnedHandle::from_raw_handle(process.process);
        // Read while it runs, so that a full pipe cannot stop it.
        drop(output_write);
        let reader = std::thread::spawn(move || {
            let mut screen = Vec::new();
            let _ = std::fs::File::from(output_read).read_to_end(&mut screen);
            screen
        });
        assert_eq!(WaitForSingleObject(child.as_raw_handle(), 60_000), 0);
        ClosePseudoConsole(console);
        String::from_utf8_lossy(&reader.join().unwrap()).into_owned()
    }
}

#[test]
fn errors_are_coloured_on_a_console() {
    let file = std::env::temp_dir().join(format!("pelago-colour-{}.pel", std::process::id()));
    std::fs::write(&file, "fn main() {\n    print(nope)\n}\n").unwrap();
    let screen = on_a_console(&format!(
        "\"{}\" check \"{}\"",
        env!("CARGO_BIN_EXE_pelago"),
        file.display()
    ));
    std::fs::remove_file(&file).unwrap();
    assert!(screen.contains("cannot find value"), "{screen:?}");
    // The console re-encodes what it was told to show, so look for a red foreground in any form.
    let red = screen.split("\x1b[").skip(1).any(|after| {
        let codes = after.split('m').next().unwrap_or("");
        codes.split(';').any(|c| c == "31" || c == "91")
    });
    assert!(red, "no colour: {screen:?}");
    // Without virtual terminal mode the codes would be characters on the screen.
    assert!(!screen.contains("[1;31merror"), "{screen:?}");
}
