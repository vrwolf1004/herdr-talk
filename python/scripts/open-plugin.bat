@echo off
rem Pick where the plugin runs, then run it.
rem   1) tui here       : the TUI pane command from herdr-plugin.toml (chat-windows), run in this cmd window
rem   2) app window     : open this plugin's mod as a draggable window (mod.open)
rem   3) app here       : under verification. Shows a warning, then opens the app in a pane (right or down)
rem The plugin root is the folder above this script (python/). The mod name is fixed, because the folder is not the plugin name.

set "PLUGIN=herdr-talk"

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
rem the same command as the chat-windows pane in herdr-plugin.toml, run from the plugin root
pushd "%~dp0.."
python -X utf8 src\talk.py run
popd
exit /b

:window
herdr-app do mod.open --name "%PLUGIN%"
exit /b

:apphere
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
