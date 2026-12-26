@echo off
setlocal DisableDelayedExpansion
rem Native local entrypoint: does not change or bypass PowerShell execution policy.
for %%V in (LARP_RUNTIME_DLL LARP_NATIVE_VI_RUNTIME LARP_OPENRR_DIR LARP_DLSS_PATH LARP_FSR_PATH LARP_CONFIG LARP_PIPELINE_CACHE_DIR LARP_DATA_DIR LARP_LOG_FILE LARP_PC_DSTORAGE) do set "%%V="
if not defined LARP_GAME_DIR if exist "%~dp0larp-game-dir.txt" set /p "LARP_GAME_DIR="<"%~dp0larp-game-dir.txt"
if not defined LARP_GAME_DIR (
    echo No game source configured in larp-game-dir.txt or LARP_GAME_DIR.
    exit /b 1
)
set "LARP_CACHE_DIR=%~dp0cache"
set "LARP_DATA_DIR=%~dp0data"
set "LARP_CONFIG=%~dp0lmb.toml"
set "LARP_PREWARM_TIER=full"
set "LARP_SHADER_PACK_ONLY=0"
pushd "%~dp0"
if errorlevel 1 exit /b 1
"%~dp0larp.exe" %*
set "LARP_EXIT_CODE=%ERRORLEVEL%"
popd
exit /b %LARP_EXIT_CODE%
