@echo off
cd /d "%~dp0"
echo Test de 30 secondes : parle normalement, tu t'entends dans le casque.
echo Ca s'arrete tout seul et enregistre test_brut.wav / test_traite.wav
target\release\rxvoice-cli.exe live --in "Microphone (Logitech PRO X" --out "Haut-parleurs (Logitech PRO X" --preset normal --set agc_enabled=1 --set agc_target_db=-18 --set agc_max_gain_db=18 --seconds 30 --record test.wav
echo.
echo Termine. Tu peux fermer cette fenetre.
pause
