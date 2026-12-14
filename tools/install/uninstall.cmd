@echo off
rem Read the whole block before the uninstaller removes its own launcher.
(
    "%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0uninstall.ps1" %*
    if errorlevel 1 (
        echo Uninstall failed. See the message above.
        pause
        exit /b 1
    )
    pause
    exit /b 0
)
