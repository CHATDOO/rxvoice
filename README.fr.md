# rxvoice

[![CI](https://github.com/CHATDOO/rxvoice/actions/workflows/ci.yml/badge.svg)](https://github.com/CHATDOO/rxvoice/actions/workflows/ci.yml)
[![Licence : MIT OR Apache-2.0](https://img.shields.io/badge/licence-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)

Cœur de traitement micro temps réel pour Windows, destiné à remplacer NVIDIA Broadcast et SteelSeries Sonar sur le micro du Logitech PRO X. Il est enveloppé dans un APO Windows (voir [`apo/`](apo/)) et piloté depuis [SonarGG](https://github.com/CHATDOO/SonarGG).

[🇬🇧 Read in English](README.md)

**Chaîne de traitement** (mono, 48 kHz en interne, blocs de 10 ms) :

1. **Suppression de bruit DeepFilterNet 3** : bibliothèque Rust officielle `libDF`, backend tract, modèle embarqué dans la DLL (sans ONNX Runtime ni fichier externe). Le traitement se fait trame par trame (480 échantillons) et **l'état du modèle et de la STFT n'est jamais réinitialisé**. L'activation et la désactivation passent par un fondu enchaîné de 20 ms avec un signal sec retardé de la même latence. Les seuils suivent les valeurs officielles (-15/35/35 dB, voir plus bas). Si le périphérique ne tourne pas à 48 kHz, le signal est rééchantillonné (sinc fenêtrée Kaiser).
2. **Passe-haut** Butterworth 24 dB/oct (90 Hz par défaut).
3. **Expandeur** vers le bas, doux : ratio 1:2, profondeur limitée, hystérésis, maintien et relâchement lent. Ce n'est pas une porte de bruit.
4. **AGC** lent, actif seulement sur la voix (désactivé par défaut).
5. **EQ voix** : Neutre, Clair, Chaud, Radio, avec un réglage de dosage.
6. **De-esser** à bande séparée (~6,5 kHz). Sa détection est relative, donc indépendante du volume de la voix, et il est transparent tant qu'il n'agit pas.
7. **Compresseur** RMS à genou doux, avec compensation de gain automatique.
8. **Limiteur** à anticipation de 1,5 ms, plafond à -1 dBFS, avec estimation des pics inter-échantillons.

Les réglages passent sans verrou de l'interface vers l'audio (atomiques). Le bypass et le mute sont appliqués par fondu, à latence constante.

## Compiler

```
cargo build --release -p rxvoice-cli                 # outil CLI
cargo build --release -p rxvoice --features mimalloc # DLL + lib statique (à faire en dernier)
cargo test  --release -p rxvoice                     # tests (latence, limiteur, entrées NaN, bypass)
tests\build_capi_test.cmd                            # test de l'API C avec MSVC
```

Fichiers produits : `target\release\rxvoice.dll` (+ `rxvoice.dll.lib`), `target\release\rxvoice.lib` (statique), et l'en-tête `include\rxvoice.h`.
Le CRT est lié statiquement (`.cargo/config.toml`) : la DLL ne dépend que de kernel32, advapi32, bcrypt et ntdll, ce qui est nécessaire pour qu'elle se charge dans audiodg. La première compilation prend 10 à 20 min, car tract est compilé avec LTO.
Options de compilation : `--features low-latency` utilise le modèle DFN3 « LL » (sans anticipation, latence ~20 ms plus basse, plus gourmand en CPU) ; `--features mimalloc` est recommandé pour la DLL.

## Outil en ligne de commande

```
rxvoice-cli process in.wav out.wav --preset normal --eq clair --ab ab.wav
rxvoice-cli process in.wav out.wav --set ns_atten_lim_db=30 --set comp_ratio=2.5
rxvoice-cli bench                              # CPU / RTF / latence / allocations
rxvoice-cli gen --speech parole.wav --out testdata   # mélanges ventilo / clavier / bruit blanc
rxvoice-cli eval --clean testdata\clean.wav --noisy testdata\mix_clavier_5dB.wav --out testdata\out
rxvoice-cli devices
rxvoice-cli live --in "PRO X" --out "PRO X" --preset normal --record test.wav
rxvoice-cli params                             # liste complète des paramètres
```

`process` affiche le RTF, le CPU par appel de 10 ms (temps réel et temps CPU du thread), la latence, et vérifie la sortie : crête, true-peak suréchantillonné 4x, échantillons à 0 dBFS ou plus, NaN, dénormaux. `--ab` écrit un fichier A/B : l'original, puis le traité.

`live` capture le micro en WASAPI partagé, applique le traitement et renvoie le résultat dans le casque. Les niveaux, le CPU et la latence s'affichent toutes les 0,5 s ; Entrée arrête. `--no-playback` n'écoute rien et sert à enregistrer seulement ; `--record x.wav` écrit `x_brut.wav` et `x_traite.wav`. Il ne se lance que manuellement.

## Préréglages et paramètres principaux

| Préréglage | Atténuation NS | Post-filtre | Expandeur | Compresseur |
|---|---|---|---|---|
| Léger  | 20 dB | 0 | -55 dB, 1:1.5, max 6 dB | -20 dB, 2:1 |
| Normal | 40 dB | 0.02 | -50 dB, 1:2, max 12 dB | -22 dB, 3:1 |
| Fort   | illimitée (100) | 0.02 | -45 dB, 1:2.5, max 20 dB | -24 dB, 4:1 |

Paramètres experts (id : nom, défaut) :
- Suppression de bruit : 5 `ns_enabled` ; 6 `ns_atten_lim_db` (100 = illimité) ; 7 `ns_postfilter` (0..0,05) ; 8-10 seuils LSNR (-15/35/35).
- Filtres et dynamique : 11-12 passe-haut ; 13-20 expandeur ; 21-24 de-esser.
- EQ et compression : 25 `eq_preset` (0 Neutre, 1 Clair, 2 Chaud, 3 Radio) ; 26 `eq_amount` ; 27-34 compresseur.
- AGC et limiteur : 35-37 AGC ; 38-40 limiteur (plafond -1 dBFS).
- Général : 0 bypass, 1 mute, 2-3 gains d'entrée et de sortie, 4 canal d'entrée (moyenne, gauche ou droite).

Pourquoi les seuils sont à -15/35/35 : avec les valeurs « économie » de libDF (-10/30/20), le modèle saute des trames selon le SNR estimé. Sur la frappe clavier, cela produisait des trous dans la voix (14 % des trames de parole). Avec les seuils officiels de `deep-filter`, on tombe à 0 % et le SI-SDR gagne +10 dB.

## Mesures (i7-12700KF, novembre 2026, Cyberpunk 2077 tournant en fond)

**Latence**
- 31,5 ms à 48 kHz avec des blocs de 480 : DF3 30 ms (STFT 10 ms et anticipation 20 ms) + limiteur 1,5 ms.
- 33,2 ms à 44,1 kHz.
- +10 ms si la taille de bloc n'est pas un multiple de 10 ms.
- Les tests vérifient la latence annoncée à ±1 échantillon par une impulsion.

**CPU**, temps CPU du thread pour un appel de 10 ms
- DF3 : 5,7 % d'un cœur P quand la charge était légère, 9 à 16 % pendant que le jeu chargeait la machine. Relancer `rxvoice-cli bench` jeu fermé.
- Chaîne voix seule : 0,5 à 0,7 %. Rééchantillonnage : environ +1 %.
- Allocations : aucune dans le code rxvoice. tract fait ~2400 petites allocations par trame, d'où mimalloc.

**Qualité** (`eval`, parole LibriVox, NS seul, préréglage Normal)

| Bruit | SI-SDR avant → après | Trames de parole coupées |
|---|---|---|
| Clavier 5 dB | 7,8 → 15,7 dB | 0,5 % |
| Ventilateur 5 dB | 2,0 → 12,0 dB | 0,5 % |
| Bruit blanc 0 dB | -3,0 → 14,2 dB | 0,6 % |
| Parole propre | transparence de 38 dB SI-SDR | 0 % |

- La chaîne complète a été poussée à +24 dB : crête à -1,00 dBFS, true-peak à -0,82 dBTP au pire.
- Aucun NaN ni dénormal dans les sorties.

## API C (voir `include/rxvoice.h`)

```c
RxVoice* rxv_create(void);  void rxv_destroy(RxVoice*);
int  rxv_prepare(RxVoice*, uint32_t sample_rate);
int  rxv_process(RxVoice*, const float* in, float* out, uint32_t frames, uint32_t channels, uint32_t rate);
int  rxv_set_param(RxVoice*, uint32_t id, float v);   float rxv_get_param(const RxVoice*, uint32_t id);
int  rxv_set_preset(RxVoice*, uint32_t preset);       // 0 Léger, 1 Normal, 2 Fort
int  rxv_get_meters(const RxVoice*, RxvMeters*);
uint32_t rxv_get_latency_samples(const RxVoice*);     float rxv_get_latency_ms(const RxVoice*);
uint32_t rxv_param_count(void); const char* rxv_param_name(uint32_t); int rxv_param_range(uint32_t, float*, float*, float*);
const char* rxv_version(void);
```

Format attendu : float32 entrelacé, de 1 à 32 canaux, de 8 à 384 kHz, traitement en place possible. Tous les canaux sont mixés en mono et la sortie est copiée sur chaque canal.
- **Threads** : `process` et `prepare` doivent être appelés depuis un seul thread audio. Les autres fonctions, sauf create et destroy, peuvent être appelées depuis n'importe quel thread.
- **Erreurs** : toute panique Rust est interceptée, et la sortie est mise à zéro en cas d'erreur.
- **Latence** : un bloc multiple de 480 échantillons à 48 kHz n'ajoute aucune latence de découpage (31,5 ms au total). Sinon, il faut compter +10 ms.

Exemple de P/Invoke pour C# :

```csharp
[DllImport("rxvoice.dll")] static extern IntPtr rxv_create();
[DllImport("rxvoice.dll")] static extern int rxv_set_param(IntPtr h, uint id, float v);
[DllImport("rxvoice.dll")] static extern int rxv_get_meters(IntPtr h, out RxvMeters m); // struct de 16 floats, LayoutKind.Sequential
```

## APO Windows (Audio Processing Object)

Le dossier `apo/` enveloppe rxvoice dans un APO COM en mode utilisateur, chargé par `audiodg.exe` (sans pilote noyau ni périphérique virtuel) : toutes les applications reçoivent la voix traitée. Le principe est celui d'Equalizer APO.

- **Compiler** : `cargo build --release -p rxvoice --features mimalloc`, puis `apo\build.cmd` (MSVC x64, CRT statique).
- **Installer / désinstaller** : depuis l'interface SonarGG, ou avec `apo\install.ps1` / `apo\uninstall.ps1` en administrateur (`-DryRun` affiche tout ; sauvegardes dans `C:\Program Files\rxvoice-apo\backup\`).
- **Piloter** : `rxapo-ctl` (status, enable/disable, préréglages, paramètres) via la mémoire partagée `Global\rxvoice_apo_v1` (repli fichier `%ProgramData%\rxvoice-apo\shm_v1.bin`) ; les réglages sont enregistrés dans `%ProgramData%\rxvoice-apo\settings.txt`.
- Détails (options d'installation, disposition de la mémoire partagée, notes temps réel) : [`apo/README.fr.md`](apo/README.fr.md).

## Licences

- DeepFilterNet (code `libDF` et poids du modèle DeepFilterNet3) : © Hendrik Schröter, double licence **MIT ou Apache-2.0**. Les textes sont dans `third_party/DeepFilterNet/LICENSE-*` et le commit d'origine dans `UPSTREAM_COMMIT.txt`. Seul le manifeste a été réduit ; une adaptation minime a été faite pour tract 0.21.19 (`symbols`).
- tract (Sonos) : MIT ou Apache-2.0. mimalloc : MIT.
- Code rxvoice : MIT ou Apache-2.0 (voir [`LICENSE-MIT`](LICENSE-MIT) et [`LICENSE-APACHE`](LICENSE-APACHE)).
- Matériel de test (non redistribué, dossier `testdata/`) : extrait LibriVox « Short Story Collection 114 » (domaine public) ; échantillons Freesound 33711 (CC BY-NC 3.0), 2530 (CC BY 3.0), 573577 (CC0), fournis avec le dépôt DeepFilterNet.
