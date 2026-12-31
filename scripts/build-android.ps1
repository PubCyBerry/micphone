$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

if (Test-Path "$env:USERPROFILE\.cargo\bin") {
    $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
}

# Locate JAVA_HOME (check env, then mise Temurin 17)
if (-not $env:JAVA_HOME -or -not (Test-Path "$env:JAVA_HOME\bin\javac.exe")) {
    $miseExe = "$env:LOCALAPPDATA\Microsoft\WinGet\Packages\jdx.mise_Microsoft.Winget.Source_8wekyb3d8bbwe\mise\bin\mise.exe"
    if (Test-Path $miseExe) {
        $env:JAVA_HOME = (& $miseExe where java@temurin-17).Trim()
    }
}
if (-not $env:JAVA_HOME -or -not (Test-Path "$env:JAVA_HOME\bin\javac.exe")) {
    throw "JAVA_HOME with javac not found. Install JDK 17+."
}
$env:PATH = "$env:JAVA_HOME\bin;$env:PATH"

$sdkRoot = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } elseif ($env:ANDROID_SDK_ROOT) { $env:ANDROID_SDK_ROOT } else { "$env:LOCALAPPDATA\Android\Sdk" }
$buildTools = Get-ChildItem "$sdkRoot\build-tools" -Directory | Sort-Object Name -Descending | Select-Object -First 1
$platform = Get-ChildItem "$sdkRoot\platforms" -Directory | Sort-Object Name -Descending | Select-Object -First 1
$ndk = Get-ChildItem "$sdkRoot\ndk" -Directory | Sort-Object Name -Descending | Select-Object -First 1

if (-not $buildTools -or -not $platform -or -not $ndk) {
    throw "Android SDK build-tools, platform, or NDK missing under $sdkRoot"
}

$aapt2 = Join-Path $buildTools.FullName "aapt2.exe"
$d8 = Join-Path $buildTools.FullName "d8.bat"
$zipalign = Join-Path $buildTools.FullName "zipalign.exe"
$apksigner = Join-Path $buildTools.FullName "apksigner.bat"
$androidJar = Join-Path $platform.FullName "android.jar"
$ndkClang = Join-Path $ndk.FullName "toolchains\llvm\prebuilt\windows-x86_64\bin\aarch64-linux-android26-clang.cmd"

Write-Host "[1/5] Compiling libmicphone_mobile.so (Rust + AArch64 NEON Assembly, API 26+)..."
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = $ndkClang
cargo build --release -p micphone-mobile --target aarch64-linux-android

$workDir = "$repoRoot\android\build"
if (Test-Path $workDir) { Remove-Item -Recurse -Force $workDir }
New-Item -ItemType Directory -Force -Path "$workDir\compiled_res", "$workDir\gen", "$workDir\classes", "$workDir\dex", "$workDir\apk_stage\lib\arm64-v8a" | Out-Null

Write-Host "[2/5] Compiling Android vector resources & manifest with aapt2..."
Get-ChildItem "$repoRoot\android\res" -Recurse -File | ForEach-Object {
    & $aapt2 compile $_.FullName -o "$workDir\compiled_res"
}
$flatFiles = (Get-ChildItem "$workDir\compiled_res\*.flat").FullName
& $aapt2 link -o "$workDir\unaligned.apk" `
    -I $androidJar `
    --manifest "$repoRoot\android\AndroidManifest.xml" `
    --java "$workDir\gen" `
    --min-sdk-version 26 `
    --target-sdk-version 34 `
    $flatFiles

Write-Host "[3/5] Compiling zero-dependency Java sources & DEX bytecode..."
$javaSources = @(
    (Get-ChildItem "$repoRoot\android\src" -Recurse -Filter "*.java").FullName
    (Get-ChildItem "$workDir\gen" -Recurse -Filter "*.java").FullName
)
& javac -encoding UTF-8 --release 11 -classpath $androidJar -d "$workDir\classes" $javaSources
$classFiles = (Get-ChildItem "$workDir\classes" -Recurse -Filter "*.class").FullName
& $d8 --lib $androidJar --min-api 26 --release --output "$workDir\dex" $classFiles

Write-Host "[4/5] Packaging classes.dex & arm64-v8a/libmicphone_mobile.so..."
Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::ExtractToDirectory("$workDir\unaligned.apk", "$workDir\apk_stage")
Copy-Item -Force "$workDir\dex\classes.dex" "$workDir\apk_stage\classes.dex"
Copy-Item -Force "$repoRoot\target\aarch64-linux-android\release\libmicphone_mobile.so" "$workDir\apk_stage\lib\arm64-v8a\libmicphone_mobile.so"

Remove-Item -Force "$workDir\unaligned.apk"
$zip = [System.IO.Compression.ZipFile]::Open("$workDir\repacked.apk", [System.IO.Compression.ZipArchiveMode]::Create)
try {
    $stageRoot = (Resolve-Path "$workDir\apk_stage").Path
    Get-ChildItem $stageRoot -Recurse -File | ForEach-Object {
        $rel = $_.FullName.Substring($stageRoot.Length + 1).Replace('\', '/')
        # Store resources.arsc and .so uncompressed for direct mmap & minimal RAM footprint!
        $level = if ($rel -eq "resources.arsc" -or $rel.EndsWith(".so")) {
            [System.IO.Compression.CompressionLevel]::NoCompression
        } else {
            [System.IO.Compression.CompressionLevel]::Optimal
        }
        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $_.FullName, $rel, $level) | Out-Null
    }
} finally {
    $zip.Dispose()
}

New-Item -ItemType Directory -Force -Path "$repoRoot\dist" | Out-Null
& $zipalign -f -p 4 "$workDir\repacked.apk" "$workDir\aligned.apk"

Write-Host "[5/5] Signing APK (v1 + v2 + v3)..."
$keystore = "$workDir\release-signing.jks"
$prevEap = $ErrorActionPreference
$ErrorActionPreference = "Continue"
& keytool -genkeypair -keystore $keystore -storepass micphone123 -keypass micphone123 `
    -alias micphone -keyalg RSA -keysize 2048 -validity 10000 `
    -dname "CN=MicPhone, OU=Audio, O=MicPhone, L=Seoul, S=Seoul, C=KR" *> $null
$ErrorActionPreference = $prevEap

$apksignerJar = Join-Path $buildTools.FullName "lib\apksigner.jar"
& java -jar $apksignerJar sign --ks $keystore --ks-pass pass:micphone123 --key-pass pass:micphone123 `
    --out "$repoRoot\dist\micphone-mobile.apk" "$workDir\aligned.apk"
if ($LASTEXITCODE -ne 0) { throw "apksigner failed with exit code $LASTEXITCODE" }
Remove-Item -Force "$repoRoot\dist\micphone-mobile.apk.idsig" -ErrorAction SilentlyContinue

$apkKb = [Math]::Round((Get-Item "$repoRoot\dist\micphone-mobile.apk").Length / 1KB, 1)
$soKb = [Math]::Round((Get-Item "$repoRoot\target\aarch64-linux-android\release\libmicphone_mobile.so").Length / 1KB, 1)
Write-Host "Built dist\micphone-mobile.apk ($apkKb KB total, native libmicphone_mobile.so = $soKb KB)"
