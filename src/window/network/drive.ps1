# Invoked only for an explicit drive action. No network paths or user-entered commands.
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$letter=$env:RX_DRIVE
if ($letter -cnotmatch '^[A-Z]$') { throw 'Invalid drive' }
$letters=$letter
if($env:RX_KIND -eq 'iso'){
    $dev=$env:RX_DEVICE
    if($dev -notmatch '^\\\\\.\\CDROM[0-9]+$'){throw 'Invalid optical drive'}
    $image=Get-DiskImage -DevicePath $dev
    if(!$image.Attached -or [int]$image.StorageType -ne 1 -or $image.ImagePath -notmatch '\.iso$'){throw 'Not a mounted ISO'}
    if((Get-Volume -DiskImage $image).DriveLetter -notcontains [char]$letter){throw 'Volume changed'}
    $identity=$image.ImagePath
} else {
    $part=Get-Partition -DriveLetter $letter
    $disk=Get-Disk -Number $part.DiskNumber
    if($disk.IsBoot -or $disk.IsSystem -or $disk.IsOffline){throw 'Protected disk'}
    $parts=@(Get-Partition -DiskNumber $disk.Number)
    $letters=(@($parts|ForEach-Object {[string]$_.DriveLetter}|Where-Object {$_ -cmatch '^[A-Z]$'}|Sort-Object -Unique) -join '')
    if(!$letters.Contains($letter)){throw 'Volume changed'}
    if($env:RX_KIND -eq 'usb'){
        if([int]$disk.CimInstanceProperties['BusType'].Value -ne 7){throw 'Not USB'}
        $id=[int]$disk.Number
        $identity=(Get-CimInstance Win32_DiskDrive -Filter "Index=$id").PNPDeviceID
    } elseif($env:RX_KIND -eq 'vhd'){
        if([int]$disk.CimInstanceProperties['BusType'].Value -ne 15){throw 'Not a file-backed virtual disk'}
        foreach($p in $parts){
            if($p.Type -ne 'Reserved' -and [string]$p.DriveLetter -cnotmatch '^[A-Z]$'){throw 'Volume cannot be checked'}
            if(@($p.AccessPaths|Where-Object {$_ -match '^[a-z]:\\.'}).Count){throw 'Folder mount point'}
        }
        $image=Get-DiskImage -DevicePath ('\\.\PhysicalDrive'+$disk.Number)
        if(!$image.Attached -or $image.ImagePath -notmatch '\.vhdx?$'){throw 'Not a VHD'}
        $identity=$image.ImagePath
    } else {throw 'Unknown disk type'}
}
if(!$identity){throw 'Missing identity'}
if ($env:RX_OPERATION -eq 'detach'){
    if($env:RX_KIND -notin 'iso','vhd' -or $identity -cne $env:RX_ID -or $letters -cne $env:RX_VOLUMES){throw 'Disk changed'}
    Dismount-DiskImage -InputObject $image -Confirm:$false
} else {
    [pscustomobject]@{id=$identity;letters=$letters}|ConvertTo-Json -Compress
}
