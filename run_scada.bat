@echo off
chcp 65001 >nul
title SCADA Sông Hỏa - Cyber Hydro-Aegis Core
color 0B
echo ========================================================
echo    HỆ THỐNG GIÁM SÁT VÀ ĐIỀU HÀNH SCADA SÔNG HỎA
echo    Phiên bản: v2.5.0 (Windows Native GUI)
echo ========================================================
echo Đang khởi chạy hệ thống SCADA Sông Hỏa...
echo Giao diện điều hành sẽ tự động mở trong cửa sổ Windows Native.
echo.

if exist "SCADA_SongHoa.exe" (
    start "" "%~dp0SCADA_SongHoa.exe"
) else if exist "target\x86_64-pc-windows-gnu\release\SCADA_SongHoa.exe" (
    start "" "%~dp0target\x86_64-pc-windows-gnu\release\SCADA_SongHoa.exe"
) else (
    echo [LỖI] Không tìm thấy tệp SCADA_SongHoa.exe!
    echo Vui lòng đảm bảo tệp SCADA_SongHoa.exe nằm cùng thư mục với run_scada.bat.
    pause
)
