<#
  Builds an Ultrasound release, as gscode-installer's docs/release-contract.md describes:

    artifacts\ultrasound-X.Y.Z-win-x64.zip   the bundle: sound\snd_convert.exe and sound\libFLAC.dll, plus
                                             ultrasound.json (components.json with the version and each file's size
                                             and SHA-256)

  ultrasound-setup.exe isn't built here any more: gscode-installer's release train (cargo xtask train) builds every
  product's setup from these zips, for the coordinated release.

  .\release.ps1                      build the zip (refuses uncommitted changes; -AllowDirty for a test build)
  .\release.ps1 -Publish -NotesFile notes.md
                                     also create the GitHub release vX.Y.Z from them, with the zip; fails if the tag
                                     exists

  Needs Rust and, to publish, the GitHub CLI.
#>
param(
    [switch] $AllowDirty,
    [switch] $Publish,
    [string] $NotesFile
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$root = $PSScriptRoot
$id = 'ultrasound'

if (-not $AllowDirty -and (git -C $root status --porcelain --untracked-files=no)) {
    throw 'Uncommitted changes. Commit them, or pass -AllowDirty for a test build.'
}
$version = (Select-String -Path "$root\Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
$tag = "v$version"
if ($Publish) {
    if (-not $NotesFile -or -not (Test-Path $NotesFile)) { throw '-Publish needs -NotesFile <release notes .md>' }
    if (git -C $root ls-remote --tags origin "refs/tags/$tag") { throw "$tag already exists on GitHub" }
}

# The cargo binary is ultrasound.exe; it ships as snd_convert.exe, beside the libFLAC.dll it links against.
# Panic locations embed source paths: remap them so the exe doesn't name this machine's user, cargo or rustup folders
# (rustc applies the last matching prefix, so the broad user-folder map goes first). /DEBUG:NONE and strip keep the
# exe from naming a PDB or carrying symbols.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
$maps = "$env:USERPROFILE=home", "$root=.", "$cargoHome=cargo", "$rustupHome=rustup"
$env:RUSTFLAGS = (@($maps | ForEach-Object { "--remap-path-prefix=$_" }) + '-Clink-arg=/DEBUG:NONE') -join ' '
$env:CARGO_PROFILE_RELEASE_STRIP = 'symbols'
$env:CARGO_PROFILE_RELEASE_DEBUG = '0'
cargo build --release --manifest-path "$root\Cargo.toml"
if ($LASTEXITCODE) { throw "cargo build failed ($LASTEXITCODE)" }
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "$root\target" }
$built = "$targetDir\release\ultrasound.exe"
$bytes = [IO.File]::ReadAllBytes($built)
$text = [Text.Encoding]::ASCII.GetString($bytes) + "`n" + [Text.Encoding]::Unicode.GetString($bytes)
$bad = @('J:\', 'I:\SteamLibrary', $env:USERPROFILE, 'C:\Users\', '.pdb') |
    Where-Object { $text.IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0 }
if ($bad) { throw "release exe still contains: $($bad -join ', ')" }

$name = "$id-$version-win-x64"
$artifacts = Join-Path $root 'artifacts'
$stage = Join-Path $artifacts $name
$zip = "$stage.zip"
Remove-Item $stage, $zip -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$stage\sound" -Force | Out-Null
Copy-Item $built "$stage\sound\snd_convert.exe"
Copy-Item "$root\lib\libFLAC.dll" "$stage\sound\libFLAC.dll"

# components.json, packed: every file it names must be staged and nothing else may be. The copy in the zip,
# <release>.json, gets the version and each file's size and SHA-256 (a file that installs under another name is
# read from its "source").
function Write-PackedManifest([string] $Stage, [string] $Version, [string[]] $Drop = @()) {
    $manifest = Get-Content "$root\components.json" -Raw | ConvertFrom-Json
    $named = @{}
    foreach ($c in $manifest.components) {
        $c.files = @($c.files | Where-Object { $Drop -notcontains $_.path })
        foreach ($f in $c.files) {
            if (-not $f.path) { throw "$($c.id): $($f.glob) is a glob; only paths are packed here" }
            $from = if ($f.source) { $f.source } else { $f.path }
            $file = Join-Path $Stage $from
            if (-not (Test-Path $file -PathType Leaf)) { throw "$($c.id): $from isn't in the release" }
            $f | Add-Member -NotePropertyName size -NotePropertyValue (Get-Item $file).Length -Force
            $f | Add-Member -NotePropertyName sha256 -NotePropertyValue (Get-FileHash $file -Algorithm SHA256).Hash.ToLower() -Force
            $named[(Get-Item $file).FullName] = $true
        }
    }
    $extra = Get-ChildItem $Stage -Recurse -File | Where-Object { -not $named[$_.FullName] }
    if ($extra) { throw "the release holds files no component names: $($extra.FullName -join ', ')" }
    $manifest | Add-Member -NotePropertyName version -NotePropertyValue $Version -Force
    $json = $manifest | ConvertTo-Json -Depth 16
    [IO.File]::WriteAllText((Join-Path $Stage "$($manifest.release).json"), $json, [Text.UTF8Encoding]::new($false))
}
Write-PackedManifest $stage $version
[IO.Compression.ZipFile]::CreateFromDirectory($stage, $zip)
'{0}  {1:N1} MB' -f $zip, ((Get-Item $zip).Length / 1MB)

if ($Publish) {
    gh release create $tag $zip --target (git -C $root rev-parse HEAD) --title "Ultrasound $version" --notes-file $NotesFile
    if ($LASTEXITCODE) { throw "gh release create failed ($LASTEXITCODE)" }
}
