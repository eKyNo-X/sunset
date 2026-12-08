# Fetches Microsoft's Direct3D 12 runtime (the D3D12 Agility SDK, D3D12Core.dll, from Microsoft's own NuGet
# package Microsoft.Direct3D.D3D12, about 22 MB) into the D3D12 folder beside sunset.exe (`sunset get-d3d12`, and the
# first `sunset play` without it). sunset.exe asks Windows for this runtime (it exports D3D12SDKVersion = 620 and
# D3D12SDKPath = .\D3D12\, apps/sunset/src/agility.rs): without the folder no device is made. It is Microsoft's,
# under Microsoft's licence (saved beside it: read it); this repository does not carry it. The DLL is checked
# against the SHA-256 of the copy tested and against Microsoft's signature; the package against its SHA-256 when
# one is given (-Package). Ported from Sunset's scripts\get-d3d12.ps1.
param(
    [string]$Version = '1.620.2',
    # The package's SHA-256; empty: not checked (the DLL's hash and signature still are).
    [string]$Package = '',
    [string]$To = ''
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$dir = if ($To) { $To } else { Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'target\release\D3D12' }
# The SHA-256 of the copy tested: D3D12Core.dll 1.620.2.0 (first, since launchers take the first hash after that
# name as the DLL's).
$core = '70A6D47D335B4A15180544C01A35B84474522A369DC582D85FE057313A3AEAA0'
$url = "https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.d3d12/$Version/microsoft.direct3d.d3d12.$Version.nupkg"

$target = Join-Path $dir 'D3D12Core.dll'
if ((Test-Path $target) -and (Get-FileHash $target -Algorithm SHA256).Hash -eq $core) {
    Write-Host "Microsoft's Direct3D 12 runtime $Version is already in $dir"
    exit 0
}
Write-Host "Microsoft's Direct3D 12 runtime $Version (the Agility SDK), from nuget.org (about 22 MB):"
New-Item -ItemType Directory -Force $dir | Out-Null
$part = Join-Path $dir "microsoft.direct3d.d3d12.$Version.nupkg.part"
try {
    if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
        & curl.exe --location --fail --silent --show-error --progress-bar --output $part $url
        if ($LASTEXITCODE -ne 0) { throw "could not get $url" }
    } else {
        Invoke-WebRequest -Uri $url -OutFile $part -UseBasicParsing
    }
    $hash = (Get-FileHash $part -Algorithm SHA256).Hash
    if ($Package -and $hash -ne $Package) { throw "the package is not the one this build was tested with (SHA-256 $hash); not kept" }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($part)
    try {
        $entry = $zip.Entries | Where-Object FullName -eq 'build/native/bin/x64/D3D12Core.dll'
        if (-not $entry) { throw 'the package has no build/native/bin/x64/D3D12Core.dll' }
        $dll = "$target.part"
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dll, $true)
        $lic = $zip.Entries | Where-Object FullName -eq 'LICENSE.txt'
        if ($lic) { [IO.Compression.ZipFileExtensions]::ExtractToFile($lic, (Join-Path $dir 'microsoft-d3d12-license.txt'), $true) }
    } finally { $zip.Dispose() }
    $hash = (Get-FileHash $dll -Algorithm SHA256).Hash
    if ($hash -ne $core) { Remove-Item $dll -Force; throw "D3D12Core.dll is not the file this build was tested with (SHA-256 $hash); not kept" }
    $sig = Get-AuthenticodeSignature $dll
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notlike 'CN=Microsoft Corporation,*') {
        Remove-Item $dll -Force; throw "D3D12Core.dll is not validly signed by Microsoft ($($sig.Status)); not kept"
    }
    Move-Item $dll $target -Force
} finally {
    Remove-Item $part -Force -ErrorAction SilentlyContinue
}
Write-Host ('  D3D12Core.dll  {0:N1} MB, signed by Microsoft' -f ((Get-Item $target).Length / 1MB))
Write-Host "  in $dir (licence: microsoft-d3d12-license.txt beside it)"
