@echo off
rem Builds rxvoice_apo.dll, rxapo-ctl.exe and rxapo-test.exe (x64, static CRT)
rem into apo\bin. Needs target\release\rxvoice.lib (cargo build --release -p rxvoice --features mimalloc).
setlocal
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
for /f "usebackq delims=" %%i in (`"%VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VS=%%i"
if not defined VS ( echo Visual Studio C++ introuvable & exit /b 1 )
call "%VS%\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
set "APO=%~dp0"
set "ROOT=%APO%.."
set "OUT=%APO%bin"
set "OBJ=%APO%obj"
if not exist "%OUT%" mkdir "%OUT%"
if not exist "%OBJ%" mkdir "%OBJ%"
set CFLAGS=/nologo /O2 /MT /EHsc /W4 /WX- /std:c++17 /Zi /DUNICODE /D_UNICODE /DWIN32_LEAN_AND_MEAN /DNOMINMAX /I"%ROOT%\include" /I"%APO%src" /Fo"%OBJ%\\" /Fd"%OBJ%\\"
set RUSTLIBS=kernel32.lib advapi32.lib ntdll.lib bcrypt.lib userenv.lib ws2_32.lib synchronization.lib ole32.lib

echo === rxvoice_apo.dll
cl %CFLAGS% /LD "%APO%src\rxvoice_apo.cpp" /Fe"%OUT%\rxvoice_apo.dll" /link /DEBUG /OPT:REF /OPT:NOICF /DEF:"%APO%src\rxvoice_apo.def" ^
   audiobaseprocessingobject.lib audiomediatypecrt.lib "%ROOT%\target\release\rxvoice.lib" %RUSTLIBS% || exit /b 1

echo === rxapo-ctl.exe
cl %CFLAGS% "%APO%src\rxapo_ctl.cpp" /Fe"%OUT%\rxapo-ctl.exe" /link /DEBUG advapi32.lib || exit /b 1

echo === rxapo-test.exe
cl %CFLAGS% "%APO%tests\rxapo_test.cpp" /Fe"%OUT%\rxapo-test.exe" /link /DEBUG audiomediatypecrt.lib ole32.lib advapi32.lib || exit /b 1

echo OK: %OUT%
