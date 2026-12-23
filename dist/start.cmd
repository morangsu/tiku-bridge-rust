@echo off
cd /d "%~dp0"
if not exist config.json (
  copy config.example.json config.json >nul
  echo Created config.json from config.example.json
  echo Set DEEPSEEK_API_KEY or edit config.json api.apiKey before querying.
)
Tiku-Bridge.exe
pause