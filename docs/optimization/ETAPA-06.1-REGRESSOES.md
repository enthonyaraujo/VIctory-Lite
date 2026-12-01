# Etapa 06.1 — Regressões de desempenho e aposentadoria de recursos

## Baseline e método

A investigação começou na `main` em `0c18e1a`. A Etapa 04 corresponde a `e64c388`, a Etapa 05 a `9541d7b` e a política da Etapa 06 a `b88ece5`, documentada em `0c18e1a`. Os launchers locais foram preservados. Os binários disponíveis foram copiados antes do build da correção.

O parser percorreu integralmente os dois logs e extraiu contadores de frame, preparação, THIN, memória, residência, locks, fila de texturas e aposentadoria. As linhas de configuração registram os mesmos switches relevantes, incluindo DLSS Performance e Frame Generation desligado. A execução mais recente informa `experimental=false`, política de escalonamento convencional e 8 workers THIN. Os cabeçalhos identificam builds release, sem SHA do executável executado. Os logs não controlam o ponto da cena, duração, aquecimento do cache ou carga externa da máquina.

| Log em `%LOCALAPPDATA%\victory\logs` | Linhas | SHA-256 |
|---|---:|---|
| `victory-nvidia-play-20261201-183935-14568.log` | 21.252 | `C0D6503E243FC59329389941846DAA0AF68E17A3BE82C4F5DE62B0D1D681A00D` |
| `victory-nvidia-play-20261201-202742-10400.log` | 18.290 | `976D8E17F9FC2757FFB874AD38FF86C1E18F83C05367F5BD0DD318A21F8B173A` |

## Resultados das execuções reais

| Métrica | Etapa 04 | Etapa 06, perfil desligado |
|---|---:|---:|
| FPS médio das janelas com ≥1.000 draws/frame | 8,25 (26 janelas) | 6,70 (19 janelas), −18,8% |
| Preparação CPU mediana no mesmo recorte | 42,85 ms/frame | 65,4 ms/frame |
| THIN mediano no recorte, acumulado entre workers | 327,35 ms/frame | 501,5 ms/frame |
| FPS médio com ≥2.000 draws/frame | 8,20 (23 janelas) | 7,45 (14 janelas) |
| Preparação CPU mediana com ≥2.000 draws/frame | 41,6 ms/frame | 43,15 ms/frame |
| P50/P95/P99 das janelas, mediana de cada coluna, toda a sessão | 49,5 / 104,0 / 120,5 ms | 105,8 / 143,8 / 150,1 ms |
| Maior frame observado | 4.130,3 ms | 7.722,3 ms |
| RAM física disponível, primeira janela / mínimo | 5.540 / 24 MiB | 1.835 / 186 MiB |
| Commit disponível, primeira janela / mínimo | 6.531 / 335 MiB | 6.154 / 682 MiB |
| Working set / private bytes, picos | 10.821 / 19.028 MiB | 10.640 / 18.554 MiB |
| DXGI local / não local, picos nas janelas de 5 s | 4.626 / 7.045 MiB | 4.585 / 6.672 MiB |
| Backing de staging / staging em quarentena, picos | 1.024 / 913 MiB | 1.280 / 1.212 MiB |
| Maior `MakeResident` / maior `mapped()` | 347,7 / 228,2 ms | 731,0 / 36,2 ms |
| `MakeResident`, chamadas e duração cumulativa no último registro | 28.000 / 18,87 s | 61.000 / 52,95 s |
| Espera pelo lock da fila de texturas, mediana por janela | 698 ms | 913 ms |
| Espera pelo lock de submissão, mediana por janela | 0 ms | 6,63 ms |
| Idade máxima de slot pendente de textura | 188,721 s | 151,637 s |
| Pico de referências aposentadas | Sem censo | 228.009 |

A escolha do limiar muda o tamanho observado da diferença, e o recorte reproduzível explica por que os valores de preparação não coincidem com 42,6 → 55,8 ms da seleção preliminar. O agregado de THIN inclui trabalho concorrente e variação no número de chamadas. Os percentis publicados em janelas não permitem reconstruir os percentis de todos os frames da sessão. As comparações de pico de memória usam janelas independentes no tempo. Os dois logs encerraram por suspensão do título e registraram a mensagem do Streamline sobre `presentCommon()`. A atribuição causal dos engasgos precisaria de uma execução pareada.

### Sequência da execução recente, UTC

- **20:28:30,440** — 1.212 MiB de staging em quarentena em 20 blocos. A quarentena começa após a devolução da parcela e tem 2.500 ms. O contador é distinto do backing de staging vivo e da fila de referências aposentadas.
- **20:28:41,443–20:28:41,517** — ao fechar a janela do frame de 7.722,3 ms, o log cumulativo passa a registrar `MakeResident` de até 731 ms. A amostra tinha 486 MiB de RAM física disponível, 1.404 MiB de commit disponível e 319,8 ms de preparação por frame. A fila aposentada tinha 573 entradas, das quais 471 ainda estavam além da submissão concluída. O contador do driver mede duração da chamada e o log não decompõe paginação, custo de driver e trabalho externo. A janela também registra espera de submissão e trabalho de refresh.
- **20:30:23,530** — pico de 228.009 entradas aposentadas. O censo antigo inspecionou apenas as primeiras 4.096 e todas tinham marca de submissão já concluída. O censo agrupava entradas elegíveis e entradas aguardando o lag de segurança. Não há medida em bytes para esse pico, nem base para afirmar que todo o pico podia ser liberado.
- **20:30:28,694** — a amostra caiu a 14.466 entradas, uma queda líquida de 213.543 em 5,16 s, apesar de novas entradas possíveis. Houve novo crescimento para 107.926 às 20:30:33. A oscilação mostra recuperação entre rajadas. O pico tardio ocorreu depois da janela do primeiro engasgo de 7,72 s.

## Auditoria e correção

1. A Etapa 05 moveu `bury()` de `relay_land()` para `late_helper()` para acordar submissões antes da destruição. O mesmo helper libertava filas, reciclava listas e só então destruía as referências. Cada limpeza varria a fila até a primeira marca nova, separava todo o prefixo e destruía-o de uma vez. Um produtor atrasado pode inserir uma marca antiga atrás de uma marca nova. Foi possível reproduzir o bloqueio mesmo com o watermark já suficiente para a entrada antiga.
2. A Etapa 06 manteve esse mecanismo e acrescentou o censo. O perfil DXGI desligado exclui a política experimental como causa direta. As Etapas 05 e 06 ainda compartilham mudanças convencionais. O log da Etapa 04 é insuficiente para atribuir uma diferença à alteração específica de THIN, do sweep ou dos locks.
3. A correção mantém buckets ordenados pela marca de submissão. Uma thread de aposentadoria recebe o watermark após o caminho de conclusão validado e recolhe no máximo 1.024 referências por lote, fora dos locks de submissão e da fila de aposentadoria durante os destructors. O progresso continua entre lotes mesmo sem outra conclusão. Inserções tardias elegíveis despertam a thread. Se criá-la falhar, a própria chamada de conclusão recolhe em lotes.
4. `relay_land()` acorda os waiters antes de entregar a marca à limpeza. `late_helper()` continua acordando filas e reciclando listas. O marcador `STARTED + queued`, a fronteira `FINISHED` e a dedução de `VICTORY_BURY_LAG` mantêm os contratos anteriores. Marcas futuras e entradas dentro do lag continuam protegidas. A limpeza não exige esperar a GPU atingir outro ponto. Em caso de inatividade com lag pendente, a próxima conclusão ainda é necessária.
5. `sweep()` continua sem o settle periódico, exceto no caminho de diagnóstico que o exige. `texture::let_go_idle()` só retira do cache o staging cujo contador de referências e idade satisfazem as condições existentes, e continua encaminhando-o para aposentadoria. A quarentena de parcelas de staging permanece separada. A correção reduz bloqueios após elegibilidade. Rajadas protegidas ou uma taxa sustentada de produção maior que a destruição ainda podem acumular referências.

### Telemetria de aposentadoria

`retirement telemetry (5s)` conta todas as entradas por bucket em três classes, na ordem elegível, concluída aguardando lag ou publicação e além da submissão concluída. `oldest_bucket_ms` mede a idade desde a primeira entrada observada do bucket e é um limite superior após remoções parciais. `staging_bytes` e `dropping_staging_bytes` medem o footprint lógico conhecido de staging. Referências de descritores podem apontar para o mesmo backing e ficam fora do total em bytes. `dropping` separa as referências retiradas da fila cujos destructors estão rodando. Os acumulados `dropped_total`, `dropped_staging_bytes_total` e `drop_us_total` indicam o progresso da thread e tempo de parede nos destructors. O último contador pode incluir contenção no driver ou no pool. Destruir uma referência pode deixar outros proprietários ativos e não equivale a bytes físicos recuperados.

O teste determinístico de rajada reproduz 228.009 entradas elegíveis atrás de uma marca protegida, sem criar pressão física. O prefixo FIFO antigo libera zero nessa situação. A fila nova libera as 228.009 em lotes de até 1.024, no mesmo watermark, e conserva a entrada protegida. Dois testes menores cobrem a ultrapassagem e a sinalização após inserção tardia.

## Comparação controlada

As medições são feitas com os testes D3D12 release em processos novos. A usa a árvore arquivada de `e64c388`, B o teste release preservado da Etapa 05, C e D o mesmo teste release da Etapa 06 com `VICTORY_RESIDENCY=0` e `1`, respectivamente. E usa a correção e o perfil desligado. A árvore arquivada e todos os artefatos intermediários ficam em `target/stage061`.

O workload autoral usa 16 listas e 128 buffers, 8 rodadas de aquecimento e 40 amostras por execução. O comparador exige GPU ociosa, RAM física disponível ≥4 GiB e commit do sistema ≥6 GiB. Consulta o uso/budget do processo por segmento e aplica os limites de interrupção anteriores. O teste verifica os bytes do readback a cada rodada. Cargas de título e captura ETW pareada ainda são necessárias para FPS real, percentis dos frames, volume total da fila, THIN sob pressão real e atribuição de stalls. [Consulta de orçamento por processo](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/ns-d3dkmthk-_d3dkmt_queryvideomemoryinfo).

As dez execuções terminaram na RTX 3050 na ordem A–B–C–D–E–E–D–C–B–A. Cada célula mostra P50/P95/P99 em µs, na primeira e na segunda passagem. O tempo de submissão inclui conclusão da GPU nesse fixture síncrono. A rodada também inclui gravar as listas.

| Perfil | Submissão, 1ª / 2ª passagem | Rodada, 1ª / 2ª passagem |
|---|---|---|
| A | 259/518/730 · 223/282/299 | 385/667/885 · 340/414/470 |
| B | 218/282/308 · 216/273/284 | 330/426/461 · 330/395/481 |
| C | 406/962/1.353 · 205/271/316 | 587/1.243/1.582 · 318/460/483 |
| D | 252/313/663 · 221/278/327 | 380/486/788 · 334/404/464 |
| E | 275/736/974 · 219/266/314 | 403/876/1.111 · 327/393/450 |

Picos amostrados de working set e memória privada variaram de 110 a 119 MiB e de 138 a 147 MiB, respectivamente. Todas as corridas tiveram picos DXGI de 12 MiB no local e 43 MiB no não local. Os mínimos globais de RAM disponível e commit disponível foram 6.598 e 20.314 MiB. A sentinela não interrompeu nenhuma passada. Foram 400 rodadas medidas e 30 MiB de readback verificados, contando o aquecimento, com zero divergências. A suíte também passou o teste D3D12 de integridade byte a byte e pixel a pixel com fence.

C e E variaram nas caudas entre as duas passagens. A diferença entre as etapas não se repetiu de forma consistente nesse workload leve. O teste não apresenta frames nem reproduz a produção de referências da cutscene. A evidência para o bloqueio da fila é o teste determinístico de rajada. A alteração ainda precisa ser observada em sessão interativa pareada, junto de latência de `MakeResident`, THIN, locks, volume de backing e percentis de frame. Os logs históricos das duas execuções chegaram abaixo dos limites definidos para ensaios novos.

Reprodução local com `python target/stage061/compare.py`. O comparador executa `stage04_d3d12_submission_benchmark --ignored --nocapture --test-threads=1` nos quatro binários release, usando `VICTORY_ADAPTER=RTX`, `VICTORY_ADAPTIVE_MEMORY=0`, `VICTORY_BUFFERS_AHEAD=0` e `VICTORY_WAIT_RESIDENT=1`. A GPU ociosa foi verificada por duas leituras consecutivas de até 5%, espaçadas por 1 s. Os resultados brutos estão em `target/stage061/comparison.log`.

| Perfil | SHA-256 do executável de teste release |
|---|---|
| A | `AAEFEDF4741869197791E287DCABFCA049EA0C313B5EC1CD07869F3407A609AB` |
| B | `51ACE2EB74F0761124EF3B1AEB470D6CE059FDE80D7377403DB95D61FA1D1C9A` |
| C e D | `C7B53B6AB6A67F178FE8A956723A78296A8A2E433803ADED0AB4181C4E92556D` |
| E | `D3F0DF89B0CEBD74516DF097DBF815B011CB8B3C83AA8800CCAF3799248A09C9` |

## Validação automatizada

| Comando | Resultado |
|---|---|
| `cargo check --workspace` | OK |
| `cargo test -p victory-gpu --lib -- --test-threads=1` | 519 passaram, 0 falharam, 45 ignorados |
| `cargo test -p victory-gpu --lib --features diagnostics -- --test-threads=1` | 572 passaram, 0 falharam, 45 ignorados |
| `cargo test --workspace -- --test-threads=1` | 1.191 passaram, 0 falharam, 58 ignorados |
| `cargo clippy -p victory-gpu --all-targets` | OK, zero avisos |
| `cargo xtask policy` | OK, 312 arquivos |
| `cargo build --release -p victory` | OK, 11.719.680 bytes |

O build release emitiu um aviso `linker_messages` do MSVC para a mensagem de criação dos arquivos `.lib` e `.exp`. O workspace emitiu dois avisos da mesma classe. SHA-256 de `target/release/victory.exe` **`D839017621AED17D182F97EFDA6EF3865582B1FB0FBFECE4987ADEFDC2E8DCA6`**.
