# Checklist for Windows

`cargo xtask windows` tests a restart into the installer and a USB stick in a virtual machine. This covers what it can't. Go through it before each release, on a computer without data you need, and back it up first.

Write down the model, the version of Windows and of tuxsculpt, and what failed. After a failure, run `tuxsculpt report`.

## Restarting into the installer

Use Windows 11 on a laptop with Secure Boot and BitLocker (or device encryption) on.

- [ ] In a window that isn't an administrator's, `tuxsculpt apply` says to use one, and changes nothing.
- [ ] The wizard opens in Windows Terminal, and offers each way to install, or says why it can't.
- [ ] After the restart, the installer starts with Secure Boot on, and asks for Wi-Fi and the passwords.
- [ ] Debian, Ubuntu or Fedora starts after the install, and Windows is in the menu.
- [ ] Windows starts without its recovery key, or asks for it once. `manage-bde -status` says that protection is on again.
- [ ] Hold the power button when the installer starts. The next start is Windows, and `prepare-dualboot --undo` gives the room back.
- [ ] With a language other than English in Windows, all of this still works.

## USB stick

- [ ] `tuxsculpt make-usb` lists the stick, and never an internal disk.
- [ ] A stick that an Explorer window has open is still written and checked.
- [ ] The stick starts on another computer, and the wizard has the config's answers.

## WSL2

Use a computer with a second internal disk.

- [ ] Without WSL, `tuxsculpt apply --via wsl` says how to install it.
- [ ] The install completes while Windows runs, and Windows sees the disk again afterwards.
- [ ] `wsl --list` doesn't show `tuxsculpt-toolbox` afterwards, also after an install that failed.
- [ ] Linux is in the computer's boot menu, and starts.
