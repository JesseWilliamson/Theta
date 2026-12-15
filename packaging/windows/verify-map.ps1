param([Parameter(Mandatory = $true)][string]$Target)
$ErrorActionPreference = 'Stop'

# Hosted Windows workers use a virtual display; put a pinned software OpenGL driver
# beside the test executable only. Never copy it to the installer stage or the ZIP.
$work = Join-Path $env:RUNNER_TEMP 'theta-gl-smoke'
New-Item -ItemType Directory $work | Out-Null
$archive = Join-Path $work 'mesa.7z'
Invoke-WebRequest -Uri 'https://github.com/pal1000/mesa-dist-win/releases/download/26.3.1/mesa3d-26.3.1-release-msvc.7z' -OutFile $archive
if ((Get-FileHash $archive -Algorithm SHA256).Hash -ne '64e84cf13d67dd354640bf443ed0445e6a83afd06a5729f0750b3744d633b3f1') {
    throw 'Mesa test fixture checksum mismatch'
}
$sevenZip = Join-Path $env:ProgramFiles '7-Zip\7z.exe'
& $sevenZip x $archive "-o$work" x64/opengl32.dll x64/libgallium_wgl.dll -y
if ($LASTEXITCODE -ne 0) { throw 'Mesa test fixture extraction failed' }

$build = cargo test --locked -p meridian-map --lib --target $Target --no-run --message-format=json
if ($LASTEXITCODE -ne 0) { throw 'Windows map test compilation failed' }
$testArtifact = $build | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'meridian_map' -and $_.profile.test -and $_.executable
}
if (@($testArtifact).Count -ne 1) { throw 'Expected one Meridian test executable' }
# 7-Zip preserves the archive's x64/ directory. Windows searches beside the executable,
# not inside its subfolders, so the test must run from that same directory.
$driverDir = Join-Path $work 'x64'
foreach ($dll in @('opengl32.dll', 'libgallium_wgl.dll')) {
    if (!(Test-Path (Join-Path $driverDir $dll) -PathType Leaf)) { throw "Missing Mesa fixture DLL: $dll" }
}
Copy-Item $testArtifact.executable $driverDir
$test = Join-Path $driverDir (Split-Path -Leaf $testArtifact.executable)
$env:GALLIUM_DRIVER = 'llvmpipe'
$env:THETA_TEST_GL_RENDERER = 'llvmpipe'
& $test --include-ignored --test-threads=1
if ($LASTEXITCODE -ne 0) { throw 'Windows offline map rendering failed' }
