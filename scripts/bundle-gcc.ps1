# Copies the part of an MSYS2 UCRT64 gcc that builds a game library into a
# folder that runs from anywhere, with the packages' licenses and where their
# source is. release.yml ships it, so players need no compiler of their own.
#
#   scripts/bundle-gcc.ps1 -Msys2 C:\msys64 -Destination gcc
param(
    [Parameter(Mandatory)][string]$Msys2,
    [Parameter(Mandatory)][string]$Destination
)
$ErrorActionPreference = 'Stop'

$root = Join-Path $Msys2 'ucrt64'
$version = & "$root/bin/gcc.exe" -dumpversion
$target = "lib/gcc/x86_64-w64-mingw32/$version"

# gcc finds its headers through a folder named ucrt64, so the parts keep it.
function Copy-Part([string]$path, [string]$to = (Join-Path 'ucrt64' (Split-Path $path))) {
    $folder = Join-Path $Destination $to
    New-Item -ItemType Directory -Force $folder | Out-Null
    Copy-Item -Recurse (Join-Path $root $path) $folder
}

# The driver, and the programs it runs, all where it looks for them first.
Copy-Part 'bin/gcc.exe'
foreach ($tool in 'as', 'ld') { Copy-Part "bin/$tool.exe" "ucrt64/$target" }
foreach ($part in 'cc1.exe', 'collect2.exe', 'liblto_plugin.dll', 'include') {
    Copy-Part "$target/$part"
}

# The DLLs those need, beside them, so nothing has to be on PATH.
function Copy-Dlls([string[]]$programs, [string]$to) {
    $found = @{}
    $waiting = [Collections.Queue]@($programs)
    while ($waiting.Count) {
        $imports = & "$root/bin/objdump.exe" -p $waiting.Dequeue() |
            Select-String 'DLL Name: (\S+)' | ForEach-Object { $_.Matches[0].Groups[1].Value }
        foreach ($name in $imports) {
            if (!$found[$name] -and (Test-Path "$root/bin/$name")) {
                $found[$name] = $true
                $waiting.Enqueue("$root/bin/$name")
                Copy-Part "bin/$name" $to
            }
        }
    }
}
Copy-Dlls "$root/bin/gcc.exe" 'ucrt64/bin'
Copy-Dlls ("$root/bin/as.exe", "$root/bin/ld.exe", "$root/$target/cc1.exe",
    "$root/$target/collect2.exe", "$root/$target/liblto_plugin.dll") "ucrt64/$target"

# The C headers and the libraries a game library takes, as gcc itself lists
# them for a small DLL (generated code includes only stdint.h and string.h).
$test = New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) "bundle gcc $PID")
Set-Content "$test/a.c" @'
#include <stdint.h>
#include <string.h>
uint32_t f(char *p) { memset(p, 0, 4096); return (uint32_t)strlen(p); }
'@
$path = $env:PATH
$env:PATH = "$root/bin;$env:SystemRoot\System32"
& gcc -O1 -MD -MF "$test/a.d" -c "$test/a.c" -o "$test/a.o"
$used = (Get-Content -Raw "$test/a.d") -replace '\\ ', '?' -split '\s+'
$used += & gcc -shared -o "$test/a.dll" "$test/a.o" '-Wl,--verbose' |
    Select-String 'attempt to open (.*) succeeded' | ForEach-Object { $_.Matches[0].Groups[1].Value }
$base = (Resolve-Path $root).Path + '\'
$used | Where-Object { $_ -match '^[A-Za-z]:[^?]*$' } | ForEach-Object { [IO.Path]::GetFullPath($_) } |
    Where-Object { $_.StartsWith($base, 'OrdinalIgnoreCase') } | Sort-Object -Unique |
    ForEach-Object { Copy-Part $_.Substring($base.Length) }

# Licenses, and the exact source of every package a file came from.
$pacman = Join-Path $Msys2 'usr/bin/pacman.exe'
$files = Get-ChildItem -Recurse -File $Destination |
    ForEach-Object { '/' + $_.FullName.Substring((Resolve-Path $Destination).Path.Length + 1).Replace('\', '/') } |
    ForEach-Object { if ($_ -match '(?<!plugin)\.dll$|/(as|ld)\.exe$') { '/ucrt64/bin/' + (Split-Path -Leaf $_) } else { $_ } } |
    Sort-Object -Unique
$packages = & $pacman -Qqo $files | Sort-Object -Unique
# These packages come without a license file. Any other one stops the script.
$elsewhere = @{
    'gmp' = 'binutils/COPYING3.LIB'
    'mpc' = 'binutils/COPYING3.LIB'
    'mpfr' = 'binutils/COPYING3.LIB'
    'isl' = 'isl/LICENSE'
}
$islLicense = New-Item -ItemType Directory -Force (Join-Path $Destination 'licenses/isl')
Copy-Item "$PSScriptRoot/isl-license.txt" (Join-Path $islLicense 'LICENSE')
$notice = @(
    'This folder holds parts of the GNU C compiler (gcc), GNU Binutils, the',
    'MinGW-w64 runtime and the libraries they need, unmodified, as packaged by',
    'MSYS2 (https://www.msys2.org). gen5 runs it as a separate program to compile',
    'a game on your PC. gcc and Binutils are under the GNU GPL version 3 or later;',
    'licenses/ holds the license of each package.',
    '',
    'Source code of these exact versions:',
    ''
)
$versions = @{}
& $pacman -Q | ForEach-Object { $name, $version = $_ -split ' '; $versions[$name] = $version }
foreach ($package in $packages) {
    $version = $versions[$package]
    $entry = "$Msys2/var/lib/pacman/local/$package-$version"
    $description = (Get-Content -Raw "$entry/desc") -replace "`r"
    $field = { param($name) [regex]::Match($description, "(?s)%$name%\n(.*?)(\n\n|$)").Groups[1].Value -replace "\n", ', ' }
    # A split package is built from the source package named by its base.
    $source = (& $field 'BASE') -replace '^mingw-w64-ucrt-x86_64-', 'mingw-w64-'
    $notice += "$package $version ($(& $field 'LICENSE'))"
    $notice += "  https://repo.msys2.org/mingw/sources/$source-$version.src.tar.zst"
    $licenses = Get-Content "$entry/files" | Where-Object { $_ -match '^ucrt64/share/licenses/.*[^/]$' }
    if (!$licenses) {
        $where = $elsewhere[$package -replace '^mingw-w64-ucrt-x86_64-', '']
        if (!$where) { throw "$package has no license file" }
        $notice += "  license: $where"
    }
    foreach ($license in $licenses) {
        $part = $license -replace '^ucrt64/', ''
        Copy-Part $part ('licenses/' + (Split-Path ($part -replace '^share/licenses/', '')))
    }
}
Set-Content (Join-Path $Destination 'README.txt') $notice

# Build that DLL again the way gen5 does, with nothing of MSYS2 on PATH.
$gcc = (Resolve-Path "$Destination/ucrt64/bin/gcc.exe").Path
Remove-Item "$test/a.o", "$test/a.dll"
$env:PATH = "$env:SystemRoot\System32"
& $gcc -O1 -c "$test/a.c" -o "$test/a.o"
if ($LASTEXITCODE -eq 0) { & $gcc -shared -o "$test/a.dll" "$test/a.o" }
$works = $LASTEXITCODE -eq 0
$env:PATH = $path
Remove-Item -Recurse $test
if (!$works) { throw 'the bundled gcc does not work on its own' }
