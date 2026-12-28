@echo off
setlocal EnableExtensions DisableDelayedExpansion

set "SCRIPT_DIR=%~dp0"
set "PS_LAUNCHER=%SCRIPT_DIR%beichenmc-geyser.ps1"

if not exist "%PS_LAUNCHER%" (
    echo beichenmc-geyser: missing adjacent beichenmc-geyser.ps1 1>&2
    exit /b 2
)

if defined BEICHEN_PWSH goto :use_env_pwsh

set "PWSH_EXE=%ProgramFiles%\PowerShell\7\pwsh.exe"
if not exist "%PWSH_EXE%" (
    if defined ProgramW6432 set "PWSH_EXE=%ProgramW6432%\PowerShell\7\pwsh.exe"
)
if not exist "%PWSH_EXE%" (
    echo beichenmc-geyser: PowerShell 7 ^(pwsh.exe^) not found in Program Files 1>&2
    exit /b 2
)

"%PWSH_EXE%" -NoProfile -ExecutionPolicy Bypass -File "%PS_LAUNCHER%" %*
exit /b %ERRORLEVEL%

:use_env_pwsh
setlocal EnableDelayedExpansion
set "CANDIDATE=!BEICHEN_PWSH!"
set "DRIVE_OK="
for %%D in (A B C D E F G H I J K L M N O P Q R S T U V W X Y Z) do (
    if /I "!CANDIDATE:~0,1!"=="%%D" set "DRIVE_OK=1"
)
if not defined DRIVE_OK goto :invalid_env_pwsh
if not "!CANDIDATE:~1,2!"==":\" goto :invalid_env_pwsh
if "!CANDIDATE:~10,1!"=="" goto :invalid_env_pwsh
if /I not "!CANDIDATE:~-9!"=="\pwsh.exe" goto :invalid_env_pwsh
if not "!CANDIDATE:/=!"=="!CANDIDATE!" goto :invalid_env_pwsh
if not "!CANDIDATE:\\=!"=="!CANDIDATE!" goto :invalid_env_pwsh
if not "!CANDIDATE:\.\=!"=="!CANDIDATE!" goto :invalid_env_pwsh
if not "!CANDIDATE:\..\=!"=="!CANDIDATE!" goto :invalid_env_pwsh
set "CANDIDATE_REST=!CANDIDATE:~2!"
if not "!CANDIDATE_REST::=!"=="!CANDIDATE_REST!" goto :invalid_env_pwsh
echo(!CANDIDATE!| "%SystemRoot%\System32\findstr.exe" /R /C:"[*?]" >nul && goto :invalid_env_pwsh
if not exist "!CANDIDATE!" goto :invalid_env_pwsh
if exist "!CANDIDATE!\*" goto :invalid_env_pwsh
endlocal
"%BEICHEN_PWSH%" -NoProfile -ExecutionPolicy Bypass -File "%PS_LAUNCHER%" %*
exit /b %ERRORLEVEL%

:invalid_env_pwsh
endlocal
echo beichenmc-geyser: invalid BEICHEN_PWSH; expected absolute local drive path to existing pwsh.exe 1>&2
exit /b 2
