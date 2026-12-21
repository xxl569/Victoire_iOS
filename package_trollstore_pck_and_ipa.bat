@echo off
chcp 65001 >nul
setlocal

set "REPO_DIR=%~dp0"
if "%REPO_DIR:~-1%"=="\" set "REPO_DIR=%REPO_DIR:~0,-1%"
set "GODOT_EXE=U:\anti\yz\tools\godot\Godot_v4.3-stable_win64_console.exe"
set "LDID_EXE=U:\anti\yz\tools\ldid.exe"
set "SHELL_ZIP=%REPO_DIR%\artifacts\Victoire_iOS_Shell.zip"
if not exist "%SHELL_ZIP%" set "SHELL_ZIP=%REPO_DIR%\build\ios\Victoire_iOS_Shell.zip"
set "PCK_OUT=%REPO_DIR%\build\ios\Victoire_iOS.pck"
set "IPA_OUT=%REPO_DIR%\artifacts\Victoire_iOS_TrollStore.ipa"
set "REPORT_OUT=%REPO_DIR%\reports\ipa_report.json"

if not exist "%GODOT_EXE%" (
    echo [ERROR] Godot 4.3 executable not found: %GODOT_EXE%
    pause
    exit /b 1
)

if not exist "%SHELL_ZIP%" (
    echo [ERROR] iOS App Shell zip not found: %SHELL_ZIP%
    echo         Please download Victoire_iOS_Artifacts from GitHub Actions
    echo         and place Victoire_iOS_Shell.zip into %REPO_DIR%\artifacts\
    pause
    exit /b 1
)

echo [1/3] Exporting pure Godot 4.3 iOS PCK...
python "%REPO_DIR%\tools\package_trollstore_ipa.py" export-pck ^
  --godot "%GODOT_EXE%" ^
  --project "%REPO_DIR%\project" ^
  --preset "iOS" ^
  --output "%PCK_OUT%"
if errorlevel 1 (
    echo [FAIL] export-pck failed!
    pause
    exit /b 1
)

echo [2/3] Packaging and signing TrollStore IPA...
python "%REPO_DIR%\tools\package_trollstore_ipa.py" package ^
  --app-shell "%SHELL_ZIP%" ^
  --pck "%PCK_OUT%" ^
  --entitlements "%REPO_DIR%\platforms\ios\Entitlements_TrollStore.plist" ^
  --ldid "%LDID_EXE%" ^
  --output "%IPA_OUT%"
if errorlevel 1 (
    echo [FAIL] package failed!
    pause
    exit /b 1
)

echo [3/3] Verifying TrollStore IPA...
python "%REPO_DIR%\tools\package_trollstore_ipa.py" verify-ipa ^
  --ipa "%IPA_OUT%" ^
  --ldid "%LDID_EXE%" ^
  --report "%REPORT_OUT%"
if errorlevel 1 (
    echo [FAIL] verify-ipa failed!
    pause
    exit /b 1
)

echo.
echo [SUCCESS] TrollStore IPA ready: %IPA_OUT%
echo [REPORT]  Verification report:  %REPORT_OUT%
endlocal
