$ErrorActionPreference='Stop'
function Get-Digest([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash }
function Write-Text([string]$Path,[string]$Content) {
    [IO.File]::WriteAllText((Join-Path $PWD $Path),($Content -replace '\r?\n',([Environment]::NewLine)),[Text.UTF8Encoding]::new($false))
}
$archive='target\wintun.zip'
if(!(Test-Path -LiteralPath $archive)){
    Invoke-WebRequest -UseBasicParsing -Uri 'https://www.wintun.net/builds/wintun-0.14.1.zip' -OutFile $archive
}
if((Get-Digest $archive) -ne '07c256185d6ee3652e09fa55c0b673e2624b565e02c4b9091c79ca7d2f24ef51'){throw 'Wintun archive checksum'}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$driverDir=Join-Path $PWD ('target\wintun-'+[guid]::NewGuid().ToString())
[IO.Compression.ZipFile]::ExtractToDirectory((Join-Path $PWD $archive),$driverDir)
$dll=Join-Path $driverDir 'wintun\bin\amd64\wintun.dll'
if((Get-Digest $dll) -ne 'e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce'){throw 'Wintun x64 checksum'}
if((Get-AuthenticodeSignature -LiteralPath $dll).Status -ne 'Valid'){throw 'Wintun Authenticode'}
$exe='target\x86_64-pc-windows-msvc\release\zvonok.exe'
$out='dist\ZVONOK-portable'
[void][IO.Directory]::CreateDirectory((Join-Path $PWD $out))
Copy-Item -LiteralPath $exe -Destination "$out\ZVONOK.exe" -Force
Copy-Item -LiteralPath 'LICENSE' -Destination "$out\LICENSE.txt" -Force
Copy-Item -LiteralPath 'THIRD_PARTY_LICENSES.md' -Destination "$out\THIRD_PARTY_LICENSES.txt" -Force
Copy-Item -LiteralPath 'docs\БЫСТРЫЙ_СТАРТ.md' -Destination "$out\README.txt" -Force
Copy-Item -LiteralPath $dll -Destination dist\wintun.dll -Force
Copy-Item -LiteralPath (Join-Path $driverDir 'wintun\LICENSE.txt') -Destination dist\WINTUN-LICENSE.txt -Force
Copy-Item -LiteralPath 'docs\УСТАНОВКА.md' -Destination dist\README.txt -Force
Copy-Item -LiteralPath 'scripts\RELEASE_NOTES.md' -Destination dist\RELEASE_NOTES.md -Force
function New-Archive([string]$name,[string[]]$items){
    $temp=Join-Path $PWD ('target\'+[guid]::NewGuid().ToString()+'.zip')
    $zip=[IO.Compression.ZipFile]::Open($temp,'Create')
    try {
        foreach($item in $items){
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,(Join-Path $PWD "dist\$item"),$item,'Optimal')
        }
    } finally {$zip.Dispose()}
    $check=[IO.Compression.ZipFile]::OpenRead($temp)
    try{
        if($items.Count -ne $check.Entries.Count){throw 'ZIP entry count'}
        foreach($entry in $check.Entries){
            $stream=$entry.Open()
            try {if((Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -ne (Get-Digest "dist\$($entry.FullName)")){throw "ZIP $name $($entry.FullName)"}}finally{$stream.Dispose()}
        }
    } finally {$check.Dispose()}
    Copy-Item -LiteralPath $temp -Destination "dist\$name" -Force
    Remove-Item -LiteralPath $temp
}
New-Archive 'ZVONOK-portable.zip' @('ZVONOK-portable/ZVONOK.exe','ZVONOK-portable/LICENSE.txt','ZVONOK-portable/README.txt','ZVONOK-portable/THIRD_PARTY_LICENSES.txt')
$script=[IO.File]::ReadAllText((Join-Path $PWD 'scripts\install.bat.in'))
$script=$script.Replace('@SHA256@',(Get-Digest 'dist\ZVONOK-portable.zip')).Replace('@EXE@',(Get-Digest $exe)).Replace('@LICENSE@',(Get-Digest 'dist\WINTUN-LICENSE.txt'))
Write-Text 'dist\Uninstall.bat' $script.Replace('@REMOVE@','$true').Replace('@UNINSTALL@','')
Write-Text 'dist\Install.bat' $script.Replace('@REMOVE@','$false').Replace('@UNINSTALL@',(Get-Digest 'dist\Uninstall.bat'))
Write-Text 'dist\CheckNetwork.bat' ([IO.File]::ReadAllText((Join-Path $PWD 'scripts\check-network.bat.in')))
$items=@('CheckNetwork.bat','Install.bat','Uninstall.bat','ZVONOK-portable.zip','wintun.dll','WINTUN-LICENSE.txt','README.txt','RELEASE_NOTES.md')
New-Archive 'ZVONOK-Setup.zip' $items
$lines=foreach($file in @('ZVONOK-Setup.zip','ZVONOK-portable.zip','RELEASE_NOTES.md')){(Get-Digest "dist\$file").ToLowerInvariant()+'  '+$file}
Write-Text 'dist\SHA256SUMS.txt' (($lines -join [Environment]::NewLine)+[Environment]::NewLine)
$lines
