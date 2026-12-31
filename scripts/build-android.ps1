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
    --java "$workDir\gen" `
    --min-sdk-version 26 `
    --target-sdk-version 34 `
    --version-code $verCode `
    --version-name $verName `
    $flatFiles

Write-Host "[3/5] Compiling zero-dependency Java sources & DEX bytecode..."
$javaSources = @(
    (Get-ChildItem "$repoRoot\android\src" -Recurse -Filter "*.java").FullName
    (Get-ChildItem "$workDir\gen" -Recurse -Filter "*.java").FullName
)
& javac -encoding UTF-8 --release 11 -classpath $androidJar -d "$workDir\classes" $javaSources
$classFiles = (Get-ChildItem "$workDir\classes" -Recurse -Filter "*.class").FullName
& $d8 --lib $androidJar --min-api 26 --release --output "$workDir\dex" $classFiles

Write-Host "[4/5] Packaging classes.dex & arm64-v8a/libmicphone_mobile.so (ZIP STORE Method=0)..."
$jarExe = Join-Path $env:JAVA_HOME "bin\jar.exe"
Copy-Item -Force "$workDir\dex\classes.dex" "$workDir\apk_stage\classes.dex"
Copy-Item -Force "$repoRoot\target\aarch64-linux-android\release\libmicphone_mobile.so" "$workDir\apk_stage\lib\arm64-v8a\libmicphone_mobile.so"

# `aapt2 link` already created `unaligned.apk` with `resources.arsc` stored uncompressed (Method=0).
# Add `classes.dex` (compressed) and `lib/arm64-v8a/libmicphone_mobile.so` (Method=0 uncompressed via `u0f`).
& $jarExe uf "$workDir\unaligned.apk" -C "$workDir\apk_stage" "classes.dex"
if ($LASTEXITCODE -ne 0) { throw "jar uf classes.dex failed" }
& $jarExe u0f "$workDir\unaligned.apk" -C "$workDir\apk_stage" "lib/arm64-v8a/libmicphone_mobile.so"
if ($LASTEXITCODE -ne 0) { throw "jar u0f libmicphone_mobile.so failed" }

New-Item -ItemType Directory -Force -Path "$repoRoot\dist" | Out-Null
& $zipalign -f -p 4 "$workDir\unaligned.apk" "$workDir\aligned.apk"
if ($LASTEXITCODE -ne 0) { throw "zipalign failed" }

Write-Host "[5/5] Signing APK (v1 + v2 + v3)..."
$keystore = if ($env:ANDROID_KEYSTORE_PATH) { $env:ANDROID_KEYSTORE_PATH } else { "$repoRoot\android\community-signing.jks" }
$ksPass = if ($env:ANDROID_KEYSTORE_PASS) { $env:ANDROID_KEYSTORE_PASS } else { "micphone123" }
if (-not (Test-Path $keystore)) {
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    & keytool -genkeypair -keystore $keystore -storepass $ksPass -keypass $ksPass `
        -alias micphone -keyalg RSA -keysize 2048 -validity 10000 `
        -dname "CN=MicPhone, OU=Audio, O=MicPhone, L=Seoul, S=Seoul, C=KR" *> $null
    $ErrorActionPreference = $prevEap
}

$apksignerJar = Join-Path $buildTools.FullName "lib\apksigner.jar"
& java -jar $apksignerJar sign --ks $keystore --ks-pass "pass:$ksPass" --key-pass "pass:$ksPass" `
    --out "$repoRoot\dist\micphone-mobile.apk" "$workDir\aligned.apk"
if ($LASTEXITCODE -ne 0) { throw "apksigner failed with exit code $LASTEXITCODE" }
Remove-Item -Force "$repoRoot\dist\micphone-mobile.apk.idsig" -ErrorAction SilentlyContinue

$apkKb = [Math]::Round((Get-Item "$repoRoot\dist\micphone-mobile.apk").Length / 1KB, 1)
$soKb = [Math]::Round((Get-Item "$repoRoot\target\aarch64-linux-android\release\libmicphone_mobile.so").Length / 1KB, 1)
Write-Host "Built dist\micphone-mobile.apk ($apkKb KB total, native libmicphone_mobile.so = $soKb KB)"
