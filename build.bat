@echo off
chcp 65001 >nul
setlocal
title IX-Lang v1.5.0 — сборка компилятора ixc
cd /d "%~dp0"

echo ============================================================
echo   IX-Lang v1.5.0 — сборка компилятора ixc из исходников
echo ============================================================
echo.

where cargo >nul 2>nul
if errorlevel 1 (
  echo [!] Не найден cargo. Установите Rust: https://rustup.rs
  echo     Готовый компилятор уже лежит в bin\ixc.exe — им можно пользоваться сразу.
  goto :examples
)

echo [1/3] cargo build --release
cargo build --release
if errorlevel 1 goto :err
copy /y target\release\ixc.exe bin\ixc.exe >nul
echo     готово: bin\ixc.exe

:examples
echo.
echo [2/3] версия компилятора
bin\ixc.exe --version

echo.
echo [3/3] примеры (примеры 1.5.0 собираются в .exe)
if not exist build mkdir build
bin\ixc.exe examples\11_physics_audio_pak.ix -o build\ex11.exe --target windows-x64
if errorlevel 1 goto :err
bin\ixc.exe examples\10_grom_engine_v15.ix -o build\grom15.exe --target windows-x64
if errorlevel 1 goto :err
echo     готово: build\grom15.exe, build\ex11.exe

echo.
echo Демо-сцена:  cd demos\ix_engine_v15  ^&^&  ..\..\bin\ixc.exe build grom15.ixproj
echo Запуск:      build\grom15.exe d3d12
goto :eof

:err
echo.
echo [!] Сборка прервана из-за ошибки. Готовый bin\ixc.exe остаётся рабочим.
exit /b 1
