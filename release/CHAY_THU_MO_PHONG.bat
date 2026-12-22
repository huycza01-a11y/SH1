@echo off
chcp 65001 >nul
title SCADA Song Hoa - Che do Mo phong (Test)
cd /d "%~dp0"
echo Dang khoi dong SCADA Song Hoa (Che do Mo phong - khong cham chuot/SCADA)...
echo Trinh duyet se tu mo tai http://127.0.0.1:7860
deskdive.exe songhoa --simulate
pause
