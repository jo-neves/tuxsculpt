# Describes the partition that Windows is on, and whether this is an administrator.
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$partition = Get-Partition -DriveLetter $env:SystemDrive[0]
$disk = $partition | Get-Disk
[ordered]@{
    is_administrator = ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    disk = [int]$disk.Number
    partition = $partition.Guid
    free = [uint64]$disk.LargestFreeExtent
} | ConvertTo-Json -Compress
