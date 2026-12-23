@echo off
cd /d "%~dp0"
if not exist ocs-config.json (
  echo ocs-config.json not found
  pause
  exit /b 1
)
type ocs-config.json | clip
echo OCS config copied to clipboard.
echo Paste it into OCS: General -^> Global Settings -^> Question Bank Config.
pause