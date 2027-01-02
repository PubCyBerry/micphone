$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

if (Test-Path "$env:USERPROFILE\.cargo\bin") {
    $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
}

# Locate JAVA_HOME (used strictly for jar/keytool/apksigner APK packaging & v2/v3 signing, zero javac/d8!)
if (-not $env:JAVA_HOME -or -not (Test-Path "$env:JAVA_HOME\bin\jar.exe")) {
    $miseExe = "$env:LOCALAPPDATA\Microsoft\WinGet\Packages\jdx.mise_Microsoft.Winget.Source_8wekyb3d8bbwe\mise\bin\mise.exe"
    if (Test-Path $miseExe) {
        $env:JAVA_HOME = (& $miseExe where java@temurin-17).Trim()
    }
}
if (-not $env:JAVA_HOME -or -not (Test-Path "$env:JAVA_HOME\bin\jar.exe")) {
    throw "JAVA_HOME with jar/keytool/java not found."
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
$zipalign = Join-Path $buildTools.FullName "zipalign.exe"
$androidJar = Join-Path $platform.FullName "android.jar"
# Target strictly arm64-v8a + Android 13 (API 33) and above
$ndkClang = Join-Path $ndk.FullName "toolchains\llvm\prebuilt\windows-x86_64\bin\aarch64-linux-android33-clang.cmd"

Write-Host "[1/4] Compiling libsoundlink_mobile.so (100% Rust + AArch64 NEON Assembly, Android 13+ API 33, arm64-v8a)..."
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = $ndkClang
# A function that none of the linked libraries has would only show when the app does not start.
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS = "-C link-arg=-Wl,-z,defs"
cargo build --release -p soundlink-mobile --target aarch64-linux-android
if ($LASTEXITCODE -ne 0) { throw "cargo build -p soundlink-mobile failed with exit code $LASTEXITCODE" }

$workDir = "$repoRoot\android\build"
if (Test-Path $workDir) { Remove-Item -Recurse -Force $workDir }
New-Item -ItemType Directory -Force -Path "$workDir\compiled_res", "$workDir\apk_stage\lib\arm64-v8a" | Out-Null

# The classes Android starts by name. All their methods are native.
cargo run --release --quiet -p soundlink-dex -- "$workDir\apk_stage\classes.dex"
if ($LASTEXITCODE -ne 0) { throw "soundlink-dex failed with exit code $LASTEXITCODE" }

Write-Host "[2/4] Linking Android 13+ NativeActivity manifest & vector icon with aapt2..."
$manifestXml = Get-Content "$repoRoot\android\AndroidManifest.xml" -Raw
$verName = if ($manifestXml -match 'android:versionName="([0-9]+)\.([0-9]+)\.([0-9]+)"') {
    $verCode = ([int]$Matches[1] * 10000) + ([int]$Matches[2] * 100) + [int]$Matches[3]
    "$($Matches[1]).$($Matches[2]).$($Matches[3])"
} else {
    $verCode = 200
    "0.2.0"
}
Get-ChildItem "$repoRoot\android\res" -Recurse -File | ForEach-Object {
    & $aapt2 compile $_.FullName -o "$workDir\compiled_res"
}
$flatFiles = (Get-ChildItem "$workDir\compiled_res\*.flat").FullName
& $aapt2 link -o "$workDir\unaligned.apk" `
    -I $androidJar `
    --manifest "$repoRoot\android\AndroidManifest.xml" `
    --min-sdk-version 33 `
    --target-sdk-version 35 `
    --version-code $verCode `
    --version-name $verName `
    $flatFiles
if ($LASTEXITCODE -ne 0) { throw "aapt2 link failed" }

Write-Host "[3/4] Embedding arm64-v8a/libsoundlink_mobile.so and classes.dex (ZIP STORE Method=0)..."
$jarExe = Join-Path $env:JAVA_HOME "bin\jar.exe"
Copy-Item -Force "$repoRoot\target\aarch64-linux-android\release\libsoundlink_mobile.so" "$workDir\apk_stage\lib\arm64-v8a\libsoundlink_mobile.so"

& $jarExe u0f "$workDir\unaligned.apk" -C "$workDir\apk_stage" "lib/arm64-v8a/libsoundlink_mobile.so" -C "$workDir\apk_stage" "classes.dex"
if ($LASTEXITCODE -ne 0) { throw "jar u0f failed" }

New-Item -ItemType Directory -Force -Path "$repoRoot\dist" | Out-Null
& $zipalign -f -p 4 "$workDir\unaligned.apk" "$workDir\aligned.apk"
if ($LASTEXITCODE -ne 0) { throw "zipalign failed" }

Write-Host "[4/4] Signing pure-native APK (v2 + v3)..."
$keystore = if ($env:ANDROID_KEYSTORE_PATH) { $env:ANDROID_KEYSTORE_PATH } else { "$repoRoot\android\community-signing.jks" }
$ksPass = if ($env:ANDROID_KEYSTORE_PASS) { $env:ANDROID_KEYSTORE_PASS } else { "soundlink" }
if (-not (Test-Path $keystore)) {
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    & keytool -genkeypair -keystore $keystore -storepass $ksPass -keypass $ksPass `
        -alias soundlink -keyalg RSA -keysize 2048 -validity 10000 `
        -dname "CN=Soundlink, OU=Audio, O=Soundlink, L=Seoul, S=Seoul, C=KR" *> $null
    $ErrorActionPreference = $prevEap
}

$apksignerJar = Join-Path $buildTools.FullName "lib\apksigner.jar"
& java -jar $apksignerJar sign --ks $keystore --ks-pass "pass:$ksPass" --key-pass "pass:$ksPass" `
    --out "$repoRoot\dist\soundlink-mobile.apk" "$workDir\aligned.apk"
if ($LASTEXITCODE -ne 0) { throw "apksigner failed with exit code $LASTEXITCODE" }
Remove-Item -Force "$repoRoot\dist\soundlink-mobile.apk.idsig" -ErrorAction SilentlyContinue

$apkKb = [Math]::Round((Get-Item "$repoRoot\dist\soundlink-mobile.apk").Length / 1KB, 1)
$soKb = [Math]::Round((Get-Item "$repoRoot\target\aarch64-linux-android\release\libsoundlink_mobile.so").Length / 1KB, 1)
Write-Host "Built pure-native dist\soundlink-mobile.apk ($apkKb KB total, libsoundlink_mobile.so = $soKb KB)"
