# Lume

<p align="center">
  <img src="assets/lume-logo-256.png" width="112" alt="Lume logo" />
</p>

<p align="center">
  Navegador web leve e minimalista para Windows, feito em Rust com <strong>Slint</strong> e <strong>WebView2</strong>.
</p>

<p align="center">
  <a href="https://github.com/smcgustavo/Lume/releases/latest">
    <img src="https://img.shields.io/github/v/release/smcgustavo/Lume?label=Download%20Windows&style=for-the-badge" alt="Download Windows" />
  </a>
</p>

---

## Download (Windows)

Baixe o executável pronto na página de **[Releases](https://github.com/smcgustavo/Lume/releases/latest)** (`Lume-v0.1.0-windows-x64.exe`).

- **Requisito:** Microsoft Edge WebView2 Runtime (já pré-instalado no Windows 11 e na maioria dos sistemas Windows 10).
- **Portátil:** Não requer instalação — basta executar o `.exe`. Não abre janela de terminal.
- Os dados do usuário (configurações, atalhos fixados e perfil do WebView2) ficam em `%LOCALAPPDATA%\Lume\`.

---

## Recursos

- **Interface minimalista em Rust + Slint** com barra de abas inteligente (oculta automaticamente quando há apenas 1 aba).
- **Motor WebView2 por padrão** (com suporte opcional a Servo via feature flag).
- **Tela de configurações integrada** (ícone de engrenagem):
  - **Tema:** Claro, Escuro e Cinza.
  - **Economia de memória:** Leve, Moderado e Agressivo.
  - **Motor de busca padrão:** DuckDuckGo (padrão), Google, Bing, Brave e Startpage.
  - **Medidor de RAM:** exibir ou ocultar.
  - **Cantos da janela:** arredondados ou retos (Windows 11).
- **Medidor de RAM em tempo real** somando o processo do Lume e os processos filhos do WebView2 usando *Private Working Set* (mesma métrica do Gerenciador de Tarefas do Windows).
- **Página inicial com sites fixados (pins)** e campo de busca rápida.

### Atalhos de teclado

| Atalho | Ação |
| --- | --- |
| `Ctrl + T` | Nova aba |
| `Ctrl + W` | Fechar aba atual |
| `Ctrl + Tab` | Próxima aba |
| `Ctrl + Shift + Tab` | Aba anterior |

---

## Estrutura do projeto

```text
.
├── assets/                 # Logo (SVG, PNG) e ícone do Windows (ICO)
└── crates/
    ├── browser-core/       # Modelos, omnibox, pins, configurações e persistência
    ├── browser-engine/     # Backends WebView2 (padrão) e Servo (opcional)
    └── browser-ui/         # Interface Slint, janela nativa Win32 e medidor de RAM
```

## Como compilar

Pré-requisitos no Windows:
- [Rust](https://rustup.rs/) (toolchain MSVC)
- Visual Studio Build Tools (com C++ build tools e Windows SDK / `rc.exe`)

```powershell
# Build de release (WebView2, sem console, com ícone embutido)
cargo build -p browser-ui --release
```

O binário final será gerado em `target\release\browser-ui.exe`.

> **Nota:** Para compilar com o backend experimental Servo em vez do WebView2, use:
> `cargo build -p browser-ui --release --no-default-features --features servo`

## Licença

Distribuído sob licença dupla [MIT](https://opensource.org/licenses/MIT) ou [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0).
