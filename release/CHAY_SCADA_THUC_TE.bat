@echo off
chcp 65001 >nul
title SCADA Song Hoa - Che do Chay Thuc te
cd /d "%~dp0"
echo Dang khoi dong SCADA Song Hoa (Live Desktop Capture)...
echo Trinh duyet se tu mo tai http://127.0.0.1:7860
deskdive.exe songhoa
pause
