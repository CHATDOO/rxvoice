@echo off
rem Builds and runs the C ABI smoke test against target\release\rxvoice.dll (MSVC x64).
setlocal
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
"%VSWHERE%" -latest -products * -property installationPath > "%TEMP%\rxv_vs_path.txt"
set /p VS=<"%TEMP%\rxv_vs_path.txt"
if not defined VS ( echo Visual Studio introuvable & exit /b 1 )
call "%VS%\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
set "ROOT=%~dp0.."
if not exist "%ROOT%\target\capi_test" mkdir "%ROOT%\target\capi_test"
cl /nologo /O2 /W3 /I"%ROOT%\include" "%ROOT%\tests\capi_test.c" /Fo"%ROOT%\target\capi_test\\" /Fe"%ROOT%\target\capi_test\capi_test.exe" /link "%ROOT%\target\release\rxvoice.dll.lib" || exit /b 1
copy /y "%ROOT%\target\release\rxvoice.dll" "%ROOT%\target\capi_test\" >nul
"%ROOT%\target\capi_test\capi_test.exe"
