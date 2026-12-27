@echo off
setlocal EnableExtensions DisableDelayedExpansion
set "offline="
set "waitForKey=1"

:options
if "%~1"=="" goto build
if /i "%~1"=="-Offline" (
    set "offline=-Offline"
) else if /i "%~1"=="-NoPause" (
    set "waitForKey="
) else (
    echo Usage: build.cmd [-Offline] [-NoPause] 1>&2
    exit /b 2
)
shift /1
goto options

:build
pushd "%~dp0" || exit /b 1
echo Building CodeSearch and CodeSearchPanel in Release mode...
rem Let Windows PowerShell use its own modules when launched from PowerShell 7.
set "PSModulePath="
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File ".\scripts\build.ps1" %offline%
set "result=%errorlevel%"
popd

echo.
if "%result%"=="0" (
    echo Build complete. Run "%~dp0bin\CodeSearchPanel.exe" to open the panel.
    echo Restart any running CodeSearch services to load the new build.
) else (
    echo Build failed. See the error above. 1>&2
)
if defined waitForKey pause
exit /b %result%
