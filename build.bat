@echo off
chcp 65001 >nul
setlocal
title IX-Lang v1.4.0 - сборка компилятора ixc
cd /d "%~dp0"

echo ============================================================
echo   IX-Lang v1.4.0 - сборка компилятора ixc из исходников
echo ============================================================
echo.

rem Проверяем Rust: компилятор написан на чистом Rust и не имеет зависимостей.
where cargo >nul 2>nul
if errorlevel 1 (
    echo ОШИБКА: не найден cargo. Установите Rust: https://rustup.rs
    pause
    exit /b 2
)

echo [1/3] cargo build --release ...
cargo build --release
if errorlevel 1 (
    echo ОШИБКА: сборка не удалась.
    pause
    exit /b 3
)

echo [2/3] копирую ixc.exe в bin ...
if not exist bin mkdir bin
copy /y "target\release\ixc.exe" "bin\ixc.exe" >nul

echo [3/3] проверяю версию ...
bin\ixc.exe --version
echo.
echo Готово: bin\ixc.exe
echo Дальше: cd examples ^&^& ..\bin\ixc.exe 01_d3d11_scene.ix -o scene.exe
echo Кросс-сборка примеров под Windows:
echo   bin\ixc.exe examples\01_d3d11_scene.ix --target windows-x64 --subsystem windows -o scene.exe
pause
endlocal
