# Removes everything from a disk, so that Windows lets go of it.
$disk = Get-Disk -Number $env:TUXSCULPT_DISK
if ($disk.CimInstanceProperties['PartitionStyle'].Value -ne 0) {
    $disk | Clear-Disk -RemoveData -RemoveOEM -Confirm:$false
}
