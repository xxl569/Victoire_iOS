@echo off
chcp 65001 >nul
setlocal
for %%I in ("%~dp0..") do set "ROOT=%%~fI"
set "GODOT_EXE=U:\anti\yz\tools\godot\Godot_v4.3-stable_win64.exe"
set "VICTOIRE_ASSET_DIR=U:\anti\yz\raw_games\1"
set "DLL_SRC=%ROOT%\target\release\lcse10_godot.dll"
set "DLL_DST=%ROOT%\project\bin\lcse10_godot.dll"

if not exist "%GODOT_EXE%" goto :no_godot
if exist "%DLL_DST%" goto :check_ext

if exist "%DLL_SRC%" (
    if not exist "%ROOT%\project\bin" mkdir "%ROOT%\project\bin"
    copy /Y "%DLL_SRC%" "%DLL_DST%" >nul
    goto :check_ext
)

echo [提示] 正在编译 lcse10_godot.dll Release 版...
set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
pushd "%ROOT%"
cargo build -p lcse10_godot --release
if errorlevel 1 (
    popd
    echo [错误] Rust 桥接库编译失败！
    pause
    exit /b 1
)
if not exist "project\bin" mkdir "project\bin"
copy /Y "target\release\lcse10_godot.dll" "project\bin\lcse10_godot.dll" >nul
popd

:check_ext
if not exist "%ROOT%\project\.godot\extension_list.cfg" (
    if not exist "%ROOT%\project\.godot" mkdir "%ROOT%\project\.godot"
    echo res://lcse10_godot.gdextension>"%ROOT%\project\.godot\extension_list.cfg"
)

echo [启动] 正在拉起《機動娼艦ヴィクトワール》Windows 1:1 实窗口试玩（资产目录: %VICTOIRE_ASSET_DIR%）...
start "" "%GODOT_EXE%" --path "%ROOT%\project"
endlocal
exit /b 0

:no_godot
echo [错误] 未找到本地 Godot 4.3: %GODOT_EXE%
pause
exit /b 1
