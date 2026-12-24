@echo off
echo Starting at %DATE% %TIME% > c:\MAOT\debug.log
echo Current dir: %CD% >> c:\MAOT\debug.log
where npm >> c:\MAOT\debug.log 2>&1
cd /d "C:\MAOT\MOATRE~1\MAOF_G4\apps\desktop" >> c:\MAOT\debug.log 2>&1
echo Changed dir to: %CD% >> c:\MAOT\debug.log
npm run tauri dev >> c:\MAOT\debug.log 2>&1
echo Done with exit code %ERRORLEVEL% >> c:\MAOT\debug.log
