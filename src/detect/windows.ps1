# Prints this computer's hardware as JSON. Numbers are used instead of names, because Windows
# translates those.
function Read-Value([string]$Path, [string]$Name) {
    (Get-ItemProperty -LiteralPath $Path -Name $Name -ErrorAction SilentlyContinue).$Name
}
$control = 'HKLM:\SYSTEM\CurrentControlSet\Control'
$computer = Get-CimInstance Win32_ComputerSystem
$processor = @(Get-CimInstance Win32_Processor)
# Only administrators can ask about these 2.
$tpm = Get-CimInstance -Namespace root/cimv2/Security/MicrosoftTpm Win32_Tpm -ErrorAction SilentlyContinue
$encrypted = @(Get-CimInstance -Namespace root/cimv2/Security/MicrosoftVolumeEncryption Win32_EncryptableVolume -ErrorAction SilentlyContinue |
    Where-Object { $_.ConversionStatus -gt 0 -or $_.ProtectionStatus -gt 0 } | ForEach-Object { $_.DeviceID })
$disks = @(Get-Disk | ForEach-Object {
    $disk = $_
    [ordered]@{
        number = [int]$disk.Number
        model = $disk.FriendlyName
        serial = $disk.SerialNumber
        size = [uint64]$disk.Size
        bus = [int]$disk.CimInstanceProperties['BusType'].Value
        style = [int]$disk.CimInstanceProperties['PartitionStyle'].Value
        guid = $disk.Guid
        signature = $disk.Signature
        is_system = [bool]($disk.IsBoot -or $disk.IsSystem)
        partitions = @(Get-Partition -DiskNumber $disk.Number -ErrorAction SilentlyContinue | ForEach-Object {
            $partition = $_
            $volume = $partition | Get-Volume -ErrorAction SilentlyContinue
            [ordered]@{
                number = [int]$partition.PartitionNumber
                guid = $partition.Guid
                size = [uint64]$partition.Size
                filesystem = $volume.FileSystem
                label = $volume.FileSystemLabel
                volume_size = [uint64]$volume.Size
                volume_free = [uint64]$volume.SizeRemaining
                is_encrypted = [bool]($volume -and $encrypted -contains $volume.UniqueId)
            }
        })
    }
})
[ordered]@{
    manufacturer = $computer.Manufacturer
    model = $computer.Model
    memory = [uint64]$computer.TotalPhysicalMemory
    vendor = $processor[0].Manufacturer
    architecture = [int]$processor[0].Architecture
    threads = [int]$computer.NumberOfLogicalProcessors
    firmware = $env:firmware_type
    secure_boot = Read-Value "$control\SecureBoot\State" 'UEFISecureBootEnabled'
    tpm = [string]$tpm.SpecVersion
    pci = @(Get-CimInstance Win32_PnPEntity -Filter "DeviceID LIKE 'PCI\\%'" | ForEach-Object { , @($_.HardwareID) })
    disks = $disks
} | ConvertTo-Json -Depth 8 -Compress
