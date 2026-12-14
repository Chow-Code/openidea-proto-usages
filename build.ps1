param([switch] $Test)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$upstreamVersion = '0.1.60'
$cache = Join-Path $root '.build'
$sdk = Join-Path $cache "openidea-$upstreamVersion/sdk/rust/openidea-plugin/Cargo.toml"

if (!(Test-Path -LiteralPath $sdk -PathType Leaf)) {
    [IO.Directory]::CreateDirectory($cache) | Out-Null
    $archive = Join-Path $cache "openidea-$upstreamVersion.tar.gz"
    curl.exe --fail --location --retry 2 --output $archive "https://codeload.github.com/l0ng-ai/openidea/tar.gz/refs/tags/v$upstreamVersion"
    if ($LASTEXITCODE -ne 0) { throw 'Could not download the OpenIDEA SDK.' }
    tar -xzf $archive -C $cache "openidea-$upstreamVersion/sdk/rust/openidea-plugin"
    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $sdk)) { throw 'Could not extract the OpenIDEA SDK.' }
}

$cargoBin = Join-Path $env:USERPROFILE '.cargo/bin'
if (Test-Path -LiteralPath $cargoBin) { $env:Path = "$cargoBin;$env:Path" }

Push-Location -LiteralPath $root
try {
    rustup target add wasm32-wasip2
    if ($LASTEXITCODE -ne 0) { throw 'Could not install the WebAssembly target.' }

    if ($Test) {
        cargo test --locked
        if ($LASTEXITCODE -ne 0) { throw 'Tests failed.' }
    }

    cargo build --locked --release --target wasm32-wasip2
    if ($LASTEXITCODE -ne 0) { throw 'Plugin build failed.' }
    [IO.Directory]::CreateDirectory((Join-Path $root 'dist')) | Out-Null
    Copy-Item -LiteralPath 'target/wasm32-wasip2/release/openidea_proto_usages.wasm' -Destination 'dist/plugin.wasm' -Force

    $manifest = Get-Content -LiteralPath 'plugin.toml' -Raw
    $version = [regex]::Match($manifest, '(?m)^version = "([0-9]+\.[0-9]+\.[0-9]+)"\r?$').Groups[1].Value
    if (!$version) { throw 'Plugin version was not found in plugin.toml.' }
    $package = Join-Path $root "dist/Proto-Usages-$version.zip"
    $stream = [IO.File]::Open($package, [IO.FileMode]::Create)
    try {
        $zip = [IO.Compression.ZipArchive]::new($stream, [IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($entry in 'plugin.toml', 'LICENSE', 'dist/plugin.wasm') {
                [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, (Join-Path $root $entry), $entry) | Out-Null
            }
        } finally {
            $zip.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
    Write-Output $package
} finally {
    Pop-Location
}
