# Benchmark: Lume vs Chrome vs Edge vs Firefox

Script automatizado (Python 3 puro, sem dependências externas) para comparar **uso de memória RAM** e **tempo de carregamento** entre **Lume**, **Google Chrome**, **Microsoft Edge** e **Mozilla Firefox** no Windows.

## Como o teste garante uma comparação justa

- **Perfil limpo e isolado em cada execução:** Chrome e Edge usam `--user-data-dir` temporário; Firefox usa `-profile` temporário (com `user.js` suprimindo o wizard inicial); o Lume usa `LOCALAPPDATA` temporário. Seus perfis reais, logins e extensões não são tocados nem distorcem os números.
- **Mesma métrica de RAM para todos os navegadores:** soma o *Private Working Set* (via Win32 `K32GetProcessMemoryInfo` / `PROCESS_MEMORY_COUNTERS_EX2`) de toda a árvore de processos (processo principal + GPU + renderers + network + WebView2/Gecko) — exatamente a mesma métrica do Gerenciador de Tarefas do Windows e do medidor interno do Lume.
- **Mesma métrica de carregamento via CDP / WebDriver BiDi:** conecta em `--remote-debugging-port` (CDP no Chrome, Edge e WebView2 do Lume; WebDriver BiDi no Firefox) para ler:
  - **Cold Start + Load (ms):** tempo real desde o lançamento do processo até `document.readyState === 'complete'` e `loadEventEnd > 0`.
  - **DOMContentLoaded (ms):** `domContentLoadedEventEnd - startTime`.
  - **Page Load (ms):** `loadEventEnd - startTime` (`PerformanceNavigationTiming`).
- **Rodadas intercaladas + mediana:** alterna os navegadores a cada rodada para reduzir variações de rede e calcula a mediana.

## Como executar

Primeiro, garanta que o binário de release do Lume está compilado e atualizado:

```powershell
cargo build -p browser-ui --release
```

### Benchmark padrão (5 sites, 3 repetições + cenário multi-abas)

```powershell
python benchmarks/run_benchmark.py
```

### Teste rápido (1 repetição, 3 sites)

```powershell
python benchmarks/run_benchmark.py --runs 1 --urls https://example.com https://news.ycombinator.com https://github.com/smcgustavo/Lume
```

### Opções úteis

| Flag | Descrição | Padrão |
| --- | --- | --- |
| `--urls ...` | Lista de URLs para testar | 5 sites variados |
| `--runs N` | Número de repetições por URL | `3` |
| `--settle S` | Segundos de estabilização de RAM após o load | `5.0` |
| `--timeout S` | Timeout por página em segundos | `30.0` |
| `--skip-multitab` | Pula o teste de múltiplas abas simultâneas | desativado |
| `--browsers lume chrome edge firefox` | Seleciona quais navegadores rodar | todos |
| `--lume-path` / `--chrome-path` / `--edge-path` / `--firefox-path` | Caminho manual de executáveis | detecção automática |

## Resultados

Cada execução gera automaticamente dois arquivos em `benchmarks/results/`:
- `benchmark_<data>_<hora>.md` — relatório em Markdown pronto para compartilhar ou colar no README.
- `benchmark_<data>_<hora>.json` — dados brutos de todas as rodadas.
