//! A QEMU virtual machine, controlled through its serial console.

use std::{
    fmt::Write as _,
    fs::File,
    io::{Read as _, Write as _},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError, channel},
    thread,
    time::{Duration, Instant},
};

/// Kernel parameters that let tests read an installed system's console. The kernel only writes errors
/// there, because its other messages would land in the middle of a command's output.
pub(crate) const CONSOLE_PARAMETERS: [&str; 3] = ["console=tty0", "console=ttyS0", "loglevel=4"];
/// Waits until an installed system can look up names on the internet.
pub(crate) const LOOKS_UP_NAMES: &str =
    "timeout 60 sh -c 'until getent hosts debian.org; do sleep 2; done'";
/// Waits until Tor can be used.
pub(crate) const WAITS_FOR_TOR: &str = "timeout 180 sh -c 'until curl --silent --max-time 20 \
     --socks5-hostname 127.0.0.1:9050 https://check.torproject.org/api/ip; do sleep 3; done'";
/// The firmware and its settings, without and with Secure Boot.
const FIRMWARE: [&str; 2] = [
    "/usr/share/OVMF/OVMF_CODE.fd",
    "/usr/share/OVMF/OVMF_VARS.fd",
];
const SECURE_FIRMWARE: [&str; 2] = [
    "/usr/share/OVMF/OVMF_CODE.secboot.fd",
    "/usr/share/OVMF/OVMF_VARS.secboot.fd",
];
/// Opens a shell on the serial console of a live system that doesn't use it by itself.
const SERIAL_LOGIN: &str = "type=11,value=io.systemd.credential:getty.ttys.serial=ttyS0";
const PROCESSORS: &str = "4";
/// How systems ask for the passphrase of their disk: Debian and Ubuntu, and then systemd, which Fedora
/// uses, and cryptsetup, which Gentoo uses with `OpenRC`.
const UNLOCK_PROMPTS: [&str; 2] = ["unlock disk", "nter passphrase"];
/// Printed by the shell after each command, before its exit code.
const DONE: &str = "e2e-exit-code:";
const PROMPT: &str = "e2e-ready>";

/// How a machine starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Firmware {
    Bios,
    Uefi,
    /// UEFI that only starts what Microsoft signed.
    SecureBoot,
    /// UEFI that starts everything until it gets its first Secure Boot keys.
    SetupMode,
}

/// What a machine is made of.
pub(crate) struct Setup<'a> {
    /// Its log is saved as this.
    pub(crate) name: &'a str,
    pub(crate) firmware: Firmware,
    /// The machine whose UEFI settings it starts with. They're empty when left out.
    pub(crate) same_computer_as: Option<&'a str>,
    /// A live system to start from.
    pub(crate) iso: Option<&'a Path>,
    /// An iPXE script to start from. Its folder is offered on the network.
    pub(crate) network_start: Option<&'a Path>,
    /// A folder the machine sees as a disk with this label.
    pub(crate) shared: Option<(&'a Path, &'a str)>,
    /// A folder the machine sees as a USB stick.
    pub(crate) usb_stick: Option<&'a Path>,
    /// The image of another USB stick, which the machine can write to and start from.
    pub(crate) usb_disk: Option<&'a Path>,
    /// Disk images. The file's name without its extension is the disk's serial number.
    pub(crate) disks: &'a [PathBuf],
    /// Connect the disks with SATA, and use a network card, that Windows has drivers for.
    pub(crate) has_sata: bool,
    /// Give it a graphics card that desktops can use.
    pub(crate) has_graphics: bool,
    /// Save everything it sends and receives as a `.pcap` file with its name.
    pub(crate) saves_traffic: bool,
    /// Where a running `swtpm` listens, to give it a TPM2 chip.
    pub(crate) tpm2: Option<&'a Path>,
    /// Like `3G`.
    pub(crate) memory: &'a str,
}

/// A running machine. Stops when dropped.
pub(crate) struct Vm {
    process: Child,
    input: ChildStdin,
    output: Receiver<Vec<u8>>,
    /// Everything on the console that wasn't waited for yet.
    unread: String,
    log: File,
    /// Where QEMU itself takes commands.
    monitor: PathBuf,
}

impl Vm {
    /// Starts a machine. Files it needs go in `folder`.
    pub(crate) fn start(folder: &Path, setup: &Setup) -> Result<Self, String> {
        let mut command = Command::new("qemu-system-x86_64");
        command
            // Only the firmware can change its settings in this mode, which Secure Boot needs.
            .args(["-machine", "q35,accel=kvm,smm=on", "-cpu", "host"])
            .args(["-m", setup.memory, "-smp", PROCESSORS])
            .args(["-serial", "stdio"])
            .arg("-no-reboot")
            // The chipset's watchdog would reset a system that just resumed from hibernation.
            .args(["-action", "watchdog=none"]);
        // Windows only has drivers for the older kinds of hardware.
        let card = if setup.has_sata {
            "e1000e"
        } else {
            "virtio-net-pci"
        };
        add_network(&mut command, card, setup.network_start);
        // The port that virtual machine managers add for the guest agent, which needs it to start.
        command
            .args(["-device", "virtio-serial", "-chardev", "null,id=agent"])
            .args([
                "-device",
                "virtserialport,chardev=agent,name=org.qemu.guest_agent.0",
            ]);
        let monitor = folder.join(format!("{}.sock", setup.name));
        // Left behind by a machine that was stopped.
        let _ = std::fs::remove_file(&monitor);
        let socket = format!("unix:{},server=on,wait=off", monitor.display());
        command.args(["-monitor", &socket]);
        // Drawing with the host's graphics card would leave nothing for a screenshot to read.
        command.args(["-display", "none"]);
        if setup.saves_traffic {
            let file = folder.join(format!("{}.pcap", setup.name));
            let dump = format!("filter-dump,id=dump,netdev=net,file={}", file.display());
            command.args(["-object", &dump]);
        }
        if setup.has_graphics {
            command.args(["-vga", "virtio"]);
        }
        if setup.firmware != Firmware::Bios {
            add_uefi(&mut command, folder, setup)?;
        }
        if let Some(iso) = setup.iso {
            // It starts before the systems that the firmware knows.
            let drive = format!(
                "if=none,id=cd,media=cdrom,readonly=on,file={}",
                iso.display()
            );
            command.args(["-drive", &drive]);
            command.args(["-device", "ide-cd,drive=cd,bus=ide.5,bootindex=0"]);
            command.args(["-smbios", SERIAL_LOGIN]);
        }
        if let Some(stick) = setup.usb_stick {
            let drive = format!(
                "if=none,id=stick,readonly=on,format=raw,file.driver=vvfat,file.dir={}",
                stick.display()
            );
            command.args(["-drive", &drive, "-device", "qemu-xhci,id=stick-port"]);
            command.args([
                "-device",
                "usb-storage,bus=stick-port.0,drive=stick,removable=on",
            ]);
        }
        if let Some(disk) = setup.usb_disk {
            let serial = disk.file_stem().unwrap_or_default().to_string_lossy();
            let drive = format!("if=none,id=usb,format=raw,file={}", disk.display());
            let device =
                format!("usb-storage,bus=usb-port.0,drive=usb,removable=on,serial={serial}");
            command.args(["-drive", &drive, "-device", "qemu-xhci,id=usb-port"]);
            command.args(["-device", &device, "-smbios", SERIAL_LOGIN]);
        }
        if let Some((shared, label)) = setup.shared {
            let drive = format!(
                "if=virtio,readonly=on,format=raw,file.driver=vvfat,file.dir={},file.label={label}",
                shared.display()
            );
            command.args(["-drive", &drive]);
        }
        add_chip(&mut command, setup);
        add_disks(&mut command, setup);
        let mut process = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|error| format!("Couldn't start qemu-system-x86_64: {error}."))?;
        let (Some(input), Some(mut console)) = (process.stdin.take(), process.stdout.take()) else {
            return Err("The machine has no console.".to_owned());
        };
        let (sender, output) = channel();
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(length @ 1..) = console.read(&mut buffer) {
                if sender.send(buffer[..length].to_vec()).is_err() {
                    return;
                }
            }
        });
        let log = folder.join(format!("{}.log", setup.name));
        let log = File::create(&log)
            .map_err(|error| format!("Couldn't create {}: {error}.", log.display()))?;
        Ok(Self {
            process,
            input,
            output,
            unread: String::new(),
            log,
            monitor,
        })
    }

    /// Unlocks the system's disk when it asks for the passphrase.
    pub(crate) fn unlock(&mut self, passphrase: &str, timeout: Duration) -> Result<(), String> {
        self.expect(&UNLOCK_PROMPTS, timeout)?;
        // cryptsetup asks first, and then throws away what was typed until it hides the input.
        thread::sleep(Duration::from_secs(1));
        self.send(&format!("{passphrase}\n"))
    }

    /// Waits until one of `texts` is on the console. Returns its position and everything before it.
    pub(crate) fn expect(
        &mut self,
        texts: &[&str],
        timeout: Duration,
    ) -> Result<(usize, String), String> {
        let end = Instant::now() + timeout;
        loop {
            let found = texts
                .iter()
                .enumerate()
                .filter_map(|(index, text)| Some((self.unread.find(text)?, index, text.len())))
                .min();
            if let Some((start, index, length)) = found {
                let before = self.unread[..start].to_owned();
                self.unread.drain(..start + length);
                return Ok((index, before));
            }
            let left = end.saturating_duration_since(Instant::now());
            let problem = match self.output.recv_timeout(left) {
                Ok(bytes) => {
                    self.log
                        .write_all(&bytes)
                        .map_err(|error| format!("Couldn't write the console's log: {error}."))?;
                    self.unread.push_str(&String::from_utf8_lossy(&bytes));
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => "it took too long".to_owned(),
                // How it ended tells a crash of the system from a stopped QEMU.
                Err(RecvTimeoutError::Disconnected) => match self.process.wait() {
                    Ok(status) => format!("the machine stopped ({status})"),
                    Err(error) => format!("the machine stopped ({error})"),
                },
            };
            let start = self.unread.len().saturating_sub(2000);
            let start = self.unread.ceil_char_boundary(start);
            return Err(format!(
                "Expected {texts:?}, but {problem}. The console's end:\n{}",
                &self.unread[start..]
            ));
        }
    }

    pub(crate) fn send(&mut self, text: &str) -> Result<(), String> {
        self.input
            .write_all(text.as_bytes())
            .and_then(|()| self.input.flush())
            .map_err(|error| format!("Couldn't write to the console: {error}."))
    }

    /// Logs in, and starts a shell that's easy to read.
    pub(crate) fn log_in(&mut self, user: &str, password: Option<&str>) -> Result<(), String> {
        self.expect(&["login: "], Duration::from_mins(5))?;
        self.send(&format!("{user}\n"))?;
        if let Some(password) = password {
            self.expect(&["Password: "], Duration::from_mins(1))?;
            self.send(&format!("{password}\n"))?;
        }
        self.open_shell(Duration::from_mins(1))
    }

    /// Starts a shell that's easy to read, once someone is signed in.
    pub(crate) fn open_shell(&mut self, timeout: Duration) -> Result<(), String> {
        // Shells turn this on when they start reading. Anything typed earlier is lost.
        self.expect(&["\x1b[?2004h"], timeout)?;
        // The prompt is in 2 parts, so that the echo of this command doesn't look like it.
        self.send("exec env TERM=dumb PS1='e2e-''ready>' bash --norc --noprofile\n")?;
        self.expect(&[PROMPT], Duration::from_mins(1))?;
        self.run("stty -echo cols 500; bind 'set enable-bracketed-paste off'")?;
        Ok(())
    }

    /// Starts a command without waiting for it.
    pub(crate) fn begin(&mut self, command: &str) -> Result<(), String> {
        self.send(&format!("{command}; echo e2e-exit-''code:$?\n"))
    }

    /// Waits for the command to end. Returns its exit code and output.
    pub(crate) fn finish(&mut self, timeout: Duration) -> Result<(i32, String), String> {
        let (_, output) = self.expect(&[DONE], timeout)?;
        let (_, code) = self.expect(&["\n"], Duration::from_secs(10))?;
        self.expect(&[PROMPT], Duration::from_secs(10))?;
        let code = code
            .trim()
            .parse()
            .map_err(|_| format!("\"{code}\" isn't an exit code."))?;
        Ok((code, output.replace('\r', "")))
    }

    /// Runs a command that has to work, and returns its output.
    pub(crate) fn run(&mut self, command: &str) -> Result<String, String> {
        self.run_with_code(command, 0)
    }

    /// Runs a command that has to succeed and can take up to `limit`, such as an install that
    /// compiles packages. Returns its output.
    pub(crate) fn run_within(&mut self, command: &str, limit: Duration) -> Result<String, String> {
        self.begin(command)?;
        let (code, output) = self.finish(limit)?;
        if code != 0 {
            return Err(format!("\"{command}\" returned {code}:\n{output}"));
        }
        Ok(output)
    }

    /// Runs a command that has to end with `code`, and returns its output.
    pub(crate) fn run_with_code(&mut self, command: &str, code: i32) -> Result<String, String> {
        self.begin(command)?;
        let (found, output) = self.finish(Duration::from_mins(30))?;
        if found != code {
            return Err(format!(
                "\"{command}\" returned {found} instead of {code}:\n{output}"
            ));
        }
        Ok(output)
    }

    /// Runs a command of QEMU itself.
    fn control(&self, command: &str) -> Result<(), String> {
        UnixStream::connect(&self.monitor)
            .and_then(|mut monitor| {
                monitor.write_all(format!("{command}\n").as_bytes())?;
                // Closing the connection too soon would lose the command.
                thread::sleep(Duration::from_millis(200));
                Ok(())
            })
            .map_err(|error| format!("Couldn't control the machine: {error}."))
    }

    /// Presses a key on the machine's keyboard.
    pub(crate) fn press(&self, key: &str) -> Result<(), String> {
        self.control(&format!("sendkey {key}"))
    }

    /// Waits until the machine turns itself off or restarts. Returns what was on the console.
    pub(crate) fn stops(&mut self, timeout: Duration) -> Result<String, String> {
        let end = Instant::now() + timeout;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.output.recv_timeout(left) {
                Ok(bytes) => {
                    self.log
                        .write_all(&bytes)
                        .map_err(|error| format!("Couldn't write the console's log: {error}."))?;
                    self.unread.push_str(&String::from_utf8_lossy(&bytes));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err("The machine didn't stop in time.".to_owned());
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(std::mem::take(&mut self.unread)),
            }
        }
    }

    /// Saves what's on the screen as a PNG file.
    pub(crate) fn screenshot(&self, path: &Path) -> Result<(), String> {
        // Otherwise an old one could be taken for the new one.
        let _ = std::fs::remove_file(path);
        self.control(&format!("screendump {} -f png", path.display()))?;
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            thread::sleep(Duration::from_millis(500));
            if std::fs::metadata(path).is_ok_and(|file| file.len() > 0) {
                return Ok(());
            }
        }
        Err("The machine didn't save a screenshot.".to_owned())
    }

    /// Turns the machine off, so that its disks are complete.
    pub(crate) fn power_off(mut self) -> Result<(), String> {
        self.send("sudo -n poweroff 2>/dev/null || systemctl poweroff\n")?;
        let end = Instant::now() + Duration::from_mins(2);
        while Instant::now() < end {
            match self.process.try_wait() {
                Ok(Some(_)) => return Ok(()),
                Ok(None) => thread::sleep(Duration::from_millis(200)),
                Err(error) => return Err(format!("Couldn't wait for the machine: {error}.")),
            }
        }
        Err("The machine didn't turn off.".to_owned())
    }
}

/// Connects a machine to the internet. With an iPXE script, it starts from the network too.
fn add_network(command: &mut Command, card: &str, script: Option<&Path>) {
    let mut network = format!("user,id=net,model={card}");
    if let Some(script) = script {
        let folder = script.parent().unwrap_or(script);
        let name = script.file_name().unwrap_or_default();
        let _ = write!(
            network,
            ",tftp={},bootfile={}",
            folder.display(),
            name.display()
        );
        command.args(["-boot", "n"]);
    }
    command.args(["-nic", &network]);
}

/// Gives a machine the TPM2 chip that `swtpm` pretends to be.
fn add_chip(command: &mut Command, setup: &Setup) {
    if let Some(chip) = setup.tpm2 {
        let socket = format!("socket,id=chip,path={}", chip.display());
        command.args(["-chardev", &socket]);
        command.args(["-tpmdev", "emulator,id=tpm,chardev=chip"]);
        command.args(["-device", "tpm-crb,tpmdev=tpm"]);
    }
}

fn add_disks(command: &mut Command, setup: &Setup) {
    for (index, disk) in setup.disks.iter().enumerate() {
        let serial = disk.file_stem().unwrap_or_default().to_string_lossy();
        let drive = format!(
            "if=none,format=raw,discard=unmap,id={serial},file={}",
            disk.display()
        );
        let kind = if setup.has_sata {
            // Each of its ports has 1 disk. The last one is for the live system.
            format!("ide-hd,bus=ide.{index}")
        } else {
            "virtio-blk-pci".to_owned()
        };
        let mut device = format!("{kind},drive={serial},serial={serial}");
        if setup.has_sata && setup.iso.is_some() {
            // The firmware forgets the systems on disks without a place in the order.
            let _ = write!(device, ",bootindex={}", index + 1);
        }
        command.args(["-drive", &drive, "-device", &device]);
    }
}

/// Gives a machine UEFI firmware, with its own copy of the settings.
fn add_uefi(command: &mut Command, folder: &Path, setup: &Setup) -> Result<(), String> {
    let is_secure = matches!(setup.firmware, Firmware::SecureBoot | Firmware::SetupMode);
    let [firmware, settings] = match setup.firmware {
        Firmware::SecureBoot => SECURE_FIRMWARE,
        // Without the settings that hold Microsoft's keys.
        Firmware::SetupMode => [SECURE_FIRMWARE[0], FIRMWARE[1]],
        Firmware::Uefi | Firmware::Bios => FIRMWARE,
    };
    if is_secure {
        command.args(["-global", "driver=cfi.pflash01,property=secure,value=on"]);
        command.args(["-global", "ICH9-LPC.disable_s3=1"]);
    }
    let settings_of = |name: &str| folder.join(format!("{name}-variables.fd"));
    let original = setup
        .same_computer_as
        .map_or_else(|| PathBuf::from(settings), settings_of);
    let variables = settings_of(setup.name);
    std::fs::copy(&original, &variables)
        .map_err(|error| format!("Couldn't copy {}: {error}.", original.display()))?;
    let code = format!("if=pflash,format=raw,readonly=on,file={firmware}");
    let variables = format!("if=pflash,format=raw,file={}", variables.display());
    command.args(["-drive", &code, "-drive", &variables]);
    Ok(())
}

impl Drop for Vm {
    fn drop(&mut self) {
        // It fails when the machine is already off.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
