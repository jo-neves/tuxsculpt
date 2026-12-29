# Checklist for Macs

Virtual machines can't replace a Mac, so go through this before each release. Use a Mac without data you need, and back it up first.

Write down the model (Apple menu > **About This Mac**), the distro, the version of tuxsculpt, and what failed. After a failure, run `tuxsculpt report`.

## Every Intel Mac

Install next to macOS, with a desktop and an encrypted disk.

- [ ] In macOS, `diskutil apfs resizeContainer` makes room. Without enough room, tuxsculpt prints this command, and it works as printed.
- [ ] The USB stick starts when you hold Option (⌥).
- [ ] The keyboard, trackpad and Wi-Fi work in the wizard, or it's clear how to connect without Wi-Fi.
- [ ] `tuxsculpt detect` shows the right model, T2 chip, Wi-Fi and camera.
- [ ] The plan keeps every macOS partition, and the install completes.
- [ ] Linux starts, and macOS still does. Holding Option (⌥) shows both.
- [ ] The disk's passphrase can be typed on the built-in keyboard.
- [ ] Wi-Fi, Bluetooth, sound, microphone, and brightness keys work.
- [ ] `apple.fn_keys` changes what the function keys do, with both values.
- [ ] Fans get faster under load.
- [ ] Sleep and waking up work.

## Installing from macOS

On an Intel Mac with a T2 chip, and on one without.

- [ ] `tuxsculpt detect` lists the disks, and shows how full macOS is.
- [ ] `sudo tuxsculpt prepare-dualboot --linux-size 60G` makes room while macOS runs, and `--undo` gives it back.
- [ ] `sudo tuxsculpt make-usb` writes a stick that starts, and the wizard has the config's answers.
- [ ] After `sudo tuxsculpt apply`, holding Option (⌥) shows "EFI Boot", and it installs next to macOS.
- [ ] The temporary partition is gone after the install, and macOS starts.
- [ ] Without choosing "EFI Boot", macOS starts as before. `prepare-dualboot --undo` removes everything.
- [ ] With a T2 chip, the message after `apply` says what to change in Startup Security Utility.

## Without a T2 chip

Use 1 Mac with Broadcom Wi-Fi that needs `wl` (such as a 2013–2015 MacBook), and 1 that doesn't.

- [ ] The normal ISO starts.
- [ ] Wi-Fi works on the installed system, and still does after a kernel update.
- [ ] The FaceTime camera shows a picture with `apple.facetime_camera` (Arch only).

## With a T2 chip (2018–2020)

Repeat it with Arch, Debian, Ubuntu and Fedora.

- [ ] With Secure Boot on, the Mac refuses the stick. With **No Security**, the ISO from `cargo xtask toolbox --release --t2` starts.
- [ ] The Touch Bar shows keys, on models that have one.
- [ ] After the first start, `systemctl status tuxsculpt-apple-firmware` (`get-apple-firmware` on Fedora) says that the firmware was copied, and Wi-Fi works.
- [ ] Without macOS on the disk, tuxsculpt says before the install that Wi-Fi won't work, and how to get the firmware.
- [ ] A kernel update from t2linux installs, and the Mac starts with it.

## With Apple's own processor

Use an M1 or M2, and an M3 if you can.

- [ ] Without `--yes`, `tuxsculpt apple-silicon-prepare` changes nothing and says what it needs.
- [ ] With `--yes`, Asahi's installer starts, asks its questions, and only offers Fedora Minimal.
- [ ] The installer downloads `tuxsculpt` and `tuxsculpt.json` as extra files.
- [ ] On the first start, both files are in `/boot/efi/asahi/extras`, and the printed command starts with only a root password set.
- [ ] That command completes. After a restart, the desktop, Wi-Fi, speakers and graphics acceleration work.
- [ ] `tuxsculpt status` knows the system, a change works, and `tuxsculpt undo` reverses it.
- [ ] Interrupt the first `apply` with Ctrl+C. It completes with `--resume`.
- [ ] macOS still starts.
- [ ] On an M3, nothing starts without `apple.experimental` and `--allow-experimental-mac`. An M3 Ultra or M4 is refused.
