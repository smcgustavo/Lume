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

Baixe o executável pronto na página de **[Releases](https://github.com/smcgustavo/Lume/releases/latest)** (`Lume-v0.1.2-windows-x64.exe`).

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

## Benchmark (Lume vs Chrome vs Edge vs Firefox)

Comparativo automatizado de consumo de memória e velocidade de carregamento (média das medianas em 5 sites variados):

- **Economia média de RAM (1 aba):** **-31,6%** vs Chrome (`200,7 MB` vs `293,6 MB`), **-42,0%** vs Edge (`346,0 MB`) e **-67,7%** vs Firefox (`620,7 MB`).
- **Economia de RAM (5 abas simultâneas):** **-31,6%** vs Chrome (`405,9 MB` vs `593,0 MB`), **-41,7%** vs Edge (`696,7 MB`) e **-55,2%** vs Firefox (`905,4 MB`), usando **10 processos** contra 19 (Chrome e Firefox) e 27 (Edge).
- **Velocidade média:** **DOMContentLoaded** praticamente empatado entre os quatro (`552,4 ms` no Lume vs `533,0 ms` no Chrome, `574,3 ms` no Edge e `522,9 ms` no Firefox); **Page Load** em `809,4 ms` (`-7,7%` mais rápido que o Firefox, `+10,3%` vs Edge e `+17,2%` vs Chrome) e **Cold Start + Load** em `1578,0 ms` (`-38,9%` mais rápido que o Firefox, `+23,3%` vs Edge e `+28,1%` vs Chrome, devido à inicialização sob demanda do WebView2).

| Métrica | Lume (`0.1.2`) | Chrome (`159.0`) | Edge (`159.0`) | Firefox (`162.0`) |
| --- | ---: | ---: | ---: | ---: |
| **RAM estabilizada (1 aba)** | **200,7 MB** | 293,6 MB | 346,0 MB | 620,7 MB |
| **Pico de RAM (1 aba)** | **226,4 MB** | 297,9 MB | 362,7 MB | 684,6 MB |
| **Processos (1 aba)** | **7,6** | 13,6 | 17,6 | 12,8 |
| **RAM estabilizada (5 abas)** | **405,9 MB** | 593,0 MB | 696,7 MB | 905,4 MB |
| **DOMContentLoaded** | 552,4 ms | 533,0 ms | 574,3 ms | **522,9 ms** |
| **Page Load** | 809,4 ms | **690,9 ms** | 734,1 ms | 876,8 ms |
| **Cold Start + Load** | 1578,0 ms | **1231,8 ms** | 1280,2 ms | 2584,0 ms |

#### Detalhe de RAM estabilizada por página (1 aba)

| Página | Lume | Chrome | Edge | Firefox |
| --- | ---: | ---: | ---: | ---: |
| `example.com` | **105,8 MB** | 194,2 MB | 242,2 MB | 520,6 MB |
| `news.ycombinator.com` | **105,8 MB** | 196,7 MB | 238,9 MB | 472,5 MB |
| `en.wikipedia.org/wiki/Rust_(programming_language)` | **178,7 MB** | 257,5 MB | 309,3 MB | 590,6 MB |
| `github.com/smcgustavo/Lume` | **189,7 MB** | 266,6 MB | 320,0 MB | 659,5 MB |
| `www.youtube.com` | **423,6 MB** | 553,0 MB | 619,7 MB | 860,6 MB |
| **Média (sem YouTube)** | **145,0 MB** | 228,8 MB | 277,6 MB | 560,8 MB |
| **Média geral (5 sites)** | **200,7 MB** | 293,6 MB | 346,0 MB | 620,7 MB |

### Ambiente de teste

- **CPU:** AMD Ryzen 5 9600X (6 núcleos / 12 threads)
- **GPU:** NVIDIA GeForce RTX 3060 Ti
- **RAM:** 16 GB
- **Sistema Operacional:** Windows 11 Pro 26H1 (Build 28000, x64)
- **Navegadores:** Lume `v0.1.2` (WebView2), Google Chrome `159.0.8154.113`, Microsoft Edge `159.0.4402.78`, Mozilla Firefox `162.0.2`

### Metodologia

- **Perfis limpos e isolados (cold cache):** cada execução usa um diretório de perfil temporário novo (`--user-data-dir` no Chrome/Edge, `-profile` com `user.js` no Firefox e `LOCALAPPDATA` temporário no Lume), sem extensões nem dados pessoais.
- **Memória RAM:** soma do *Private Working Set* (`K32GetProcessMemoryInfo` / `PROCESS_MEMORY_COUNTERS_EX2`, mesma métrica do Gerenciador de Tarefas do Windows) de toda a árvore de processos (processo principal + GPU + renderers + WebView2/Gecko), medida após 4 s de estabilização.
- **Tempo de carregamento:** coletado via `--remote-debugging-port` (CDP no Lume, Chrome e Edge; WebDriver BiDi no Firefox) usando `PerformanceNavigationTiming` para `DOMContentLoaded` e `Page Load`, mais relógio de parede desde o lançamento do processo para `Cold Start + Load`.
- **Páginas e rodadas:** 2 repetições em 5 sites (`example.com`, Wikipedia Rust, GitHub do Lume, Hacker News e YouTube) + 1 teste abrindo as 5 abas simultaneamente.
- Para reproduzir na sua máquina, execute `python benchmarks/run_benchmark.py` (veja [benchmarks/README.md](benchmarks/README.md)).

---

## Estrutura do projeto

```text
.
├── assets/                 # Logo (SVG, PNG) e ícone do Windows (ICO)
├── benchmarks/             # Script e relatórios de benchmark (Lume vs Chrome vs Edge)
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
