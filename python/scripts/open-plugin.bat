@echo off
rem Pick where the plugin runs, then run it.
rem   1) tui here       : the TUI in this cmd window. Refused while the background chat is already running.
rem   2) app window     : open the mod as a window. It uses the background chat, starting it if needed.
rem   3) app here       : under verification. Shows a warning, then opens the app in a pane (right or down).
rem The background chat is the hc terminal named herdr-talk-chat (the name the mod uses), so only one runs.
rem The plugin name is fixed here, because the folder (python) is not the plugin name.

set "PLUGIN=herdr-talk"
set "CHAT=herdr-talk-chat"
set "HC=%LOCALAPPDATA%\Programs\herdr-core\hc.exe"
if not exist "%HC%" set "HC=hc"

rem a live terminal is the one the mod reuses; hc get prints its JSON, which holds "live" only when it runs
set "BG="
for /f "delims=" %%L in ('%HC% get %CHAT% --json 2^>nul') do set "BG_JSON=%%L"
echo %BG_JSON% | findstr /c:"live" >nul && set "BG=1"

if defined BG (echo background chat: running ^(%CHAT%^)) else (echo background chat: not running)
echo.
echo   1) tui here
echo   2) app window
echo   3) app here (under verification)
set "CHOICE="
set /p "CHOICE=Choose (number): "

if "%CHOICE%"=="1" goto here
if "%CHOICE%"=="2" goto window
if "%CHOICE%"=="3" goto apphere
echo unknown choice: %CHOICE%
exit /b 1

:here
if defined BG (
    echo %CHAT% is already running in the background. Not starting a second chat.
    echo   to see it: hc attach %CHAT%   or use 2 ^(app window^)
    exit /b 1
)
rem the same command as the chat-windows pane in herdr-plugin.toml, run from the plugin root
pushd "%~dp0.."
python -X utf8 src\extend\talk.py run
popd
exit /b

:window
if defined BG (
    echo %CHAT% is already running: the window uses it, nothing new is started.
) else (
    echo no background chat yet: the window starts one.
)
herdr-app do mod.open --name "%PLUGIN%"
exit /b

:apphere
if defined BG (
    echo %CHAT% is already running: the pane uses it, nothing new is started.
) else (
    echo no background chat yet: the pane starts one.
)
echo WARNING: app here is under verification. It may not work as expected.
echo   1) right
echo   2) down
set "SIDE="
set /p "SIDE=Place (number): "
if "%SIDE%"=="1" set "DIRECTION=right"
if "%SIDE%"=="2" set "DIRECTION=down"
if not defined DIRECTION (
    echo unknown place: %SIDE%
    exit /b 1
)
herdr-app do pane.split --direction %DIRECTION% --mod "%PLUGIN%"
exit /b
