@echo off
setlocal
cd /d "%~dp0"
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul
if errorlevel 1 exit /b 1

if /I "%1"=="test" (
    C:\Users\Infer\.cargo\bin\rustc.exe --edition 2021 --test src\main.rs -o run_tests.exe
    if errorlevel 1 exit /b 1
    run_tests.exe
    exit /b %ERRORLEVEL%
)

del /q MouseBatteryControl.old.*.exe MouseBatteryControl.new.exe 2>nul

rc /nologo /fo app.res app.rc
if errorlevel 1 exit /b 1

C:\Users\Infer\.cargo\bin\rustc.exe --edition 2021 -C opt-level=z -C lto=fat -C codegen-units=1 -C strip=symbols -C panic=abort -C link-arg=app.res src\main.rs -o MouseBatteryControl.new.exe
if errorlevel 1 exit /b 1

if exist MouseBatteryControl.exe (
    move /Y MouseBatteryControl.exe MouseBatteryControl.old.%RANDOM%.exe >nul 2>&1
    if errorlevel 1 (
        echo Failed to swap existing MouseBatteryControl.exe
        exit /b 1
    )
)

move /Y MouseBatteryControl.new.exe MouseBatteryControl.exe >nul
if errorlevel 1 (
    echo Failed to activate MouseBatteryControl.new.exe
    exit /b 1
)

del /q *.pdb MouseBatteryControl.old.*.exe 2>nul
echo Built MouseBatteryControl.exe successfully.
