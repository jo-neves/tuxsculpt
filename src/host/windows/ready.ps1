# Lets another system use the disk. Fast Startup leaves Windows' partition half open. BitLocker asks for
# its recovery key when the way that the computer starts changes, unless it's paused.
$power = 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Power'
if ((Get-ItemProperty -LiteralPath $power -ErrorAction SilentlyContinue).HiberbootEnabled -eq 1) {
    Set-ItemProperty -LiteralPath $power -Name HiberbootEnabled -Value 0
}
$volume = Get-CimInstance -Namespace root/cimv2/Security/MicrosoftVolumeEncryption Win32_EncryptableVolume -ErrorAction SilentlyContinue |
    Where-Object { $_.DriveLetter -eq $env:SystemDrive -and $_.ProtectionStatus -eq 1 }
if ($volume) {
    $result = $volume | Invoke-CimMethod -MethodName DisableKeyProtectors -Arguments @{ DisableCount = [uint32]1 }
    if ($result.ReturnValue -ne 0) { throw ('BitLocker could not be paused: 0x{0:X8}.' -f $result.ReturnValue) }
}
