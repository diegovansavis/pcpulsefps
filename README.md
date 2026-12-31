# PCPulse FPS

Monitor de PC estilo MSI Afterburner em **Rust**: temperatura e uso de
CPU/GPU, clock, fan, potência, RAM e **FPS em tempo real** com overlay
visível por cima dos jogos em janela, Sem borda e fullscreen
otimizado do Windows, sem injetar nada no jogo.

## Arquitetura

- **`PCPulse.exe`** — app de bandeja + overlay transparente (Win32/GDI+,
  sem admin). Menu do ícone: mostrar/ocultar overlay, bloquear posição,
  iniciar com Windows, orientação Sem borda para overlay no jogo,
  verificar atualização, log, sair.
- **`PCPulseSvc.exe`** — serviço do Windows (SYSTEM, auto-start) que roda
  o **PresentMon** (ETW) e serve os dados por named pipe. Instalado pelo
  setup via `--install`; removido no uninstall via `--uninstall`.
- **`PresentMon.exe`** — captura FPS por ETW sem injetar nada no jogo:
  seguro com Vanguard/anticheat.
- **Sensores** — PDH (contadores de performance do Windows) + SMBIOS +
  NVML quando houver NVIDIA: tudo leitura passiva, sem driver extra.

## Recursos

- Overlay click-through (clique atravessa), 5 posições, arrastar com
  botão direito, métricas configuráveis, tamanho/fonte/cor.
- Tela cheia exclusiva esconde qualquer janela topmost comum; desenhar
  dentro dela exigiria hook/injeção. O PCPulse detecta esse modo pelo
  Windows e avisa na bandeja para usar Sem borda, sem burlar anticheat.
- FPS por processo ("auto" pega o app com mais frames) + gráfico de
  histórico e 1% low.
- Update automático delta via releases do GitHub: baixa apenas os
  arquivos novos ou alterados, valida tamanho e SHA-256, atualiza sem
  "Depois" e reinicia o serviço preservando as configurações.
- Instalador pequeno (compilado uma vez só): baixa os arquivos mais
  novos do GitHub na hora da instalação.
- Log de erros em `%LOCALAPPDATA%\PCPulse\log.txt`, só exceções reais.
- Single instance, ícone próprio, inicialização com Windows opcional.

## Build

```powershell
# precisa de Rust gnu + dlltool do MSYS2 no PATH
$env:PATH = "C:\msys64\ucrt64\bin;$env:PATH"
cargo build --release

# instalador (compila + Inno Setup)
powershell -ExecutionPolicy Bypass -File Installer\build-installer.ps1
```

Instalador: `Installer/Output/PCPulse-Setup-X.Y.Z.exe` (Inno Setup,
Pede admin só pra registrar o serviço).
