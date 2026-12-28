@echo off
setlocal

set "SCRIPT=%~dp0beichenmc.ps1"
if not exist "%SCRIPT%" (
    >&2 echo beichenmc: missing launcher script: %SCRIPT%
    exit /b 127
)

set "PWSH="
for %%I in (pwsh.exe) do set "PWSH=%%~$PATH:I"
if not defined PWSH (
    if exist "%ProgramFiles%\PowerShell\7\pwsh.exe" (
        set "PWSH=%ProgramFiles%\PowerShell\7\pwsh.exe"
    )
)
if not defined PWSH (
    >&2 echo beichenmc: PowerShell 7+ ^(pwsh.exe^) is required
    exit /b 127
)

"%PWSH%" -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT%" %*
set "RC=%ERRORLEVEL%"
exit /b %RC%
