# Etapa 02.1 — Validação do gerenciamento adaptativo de memória

28/11/2026. Base local em `main`, HEAD `90bfc49`, com as mudanças da Etapa 02 na árvore de trabalho. Os acréscimos desta validação estão nos testes de `host/memory_tests.rs` e `pool.rs`. Utilizei a RTX 3050 Laptop de 6 GB com driver 621.40, cargas próprias e shaders de teste do projeto.

**Recomendação para aprovação:** usar a política adaptativa como experimento opt-in. Com pressão alta fixa, as listas retiveram 120 MiB a menos. Ao alternar a pressão no mesmo processo, o pico de memória privada foi praticamente igual e houve 8,4 vezes mais tentativas de criar buffers de upload. A admissão especulativa também apresentou starvation em um cenário controlado. A Etapa 02.1 acrescenta cobertura e medições. A decisão de mudar o padrão fica para aprovação.

## Repetição do A/B e P99

Executei 24 pares, com um processo novo por configuração e ordem alternada a cada par. Cada processo copiou 10 MiB por rodada usando 32 listas, 36 rodadas e conferência byte a byte da última rodada. Descartei as seis primeiras rodadas de cada processo para os tempos. São 720 amostras por modo em regime, contra 90 na Etapa 02. As seis rodadas iniciais entram nos picos de memória. A pressão alta é injetada na escolha de tamanho de scratch. O relógio mede da preparação das listas até a conclusão da fence.

| Métrica | Convencional | Adaptativa |
|---|---:|---:|
| P50 / P95 / P99 da rodada (ms) | 13,53 / 22,42 / 53,06 | 12,49 / 19,39 / 34,78 |
| P99 da submissão (ms) | 0,525 | 0,264 |
| P99 da espera de fence (ms) | 11,36 | 10,83 |
| Scratch mantido pelas listas (MiB) | 136 | 16 |
| Pico de private bytes (MiB) | 295,9 | 175,5 |
| Pico de working set (MiB) | 264,7 | 146,4 |

A diferença de P99 (adaptativa menos convencional) foi **−18,28 ms**, contra **+6,46 ms** na Etapa 02. No ensaio anterior o P99 por posto mais próximo correspondia à maior de 90 amostras. No ensaio ampliado corresponde ao posto 713 de 720. Separando os pares em quatro grupos consecutivos de seis, as diferenças foram −45,36, +1,37, −40,27 e −8,49 ms. Um bootstrap pareado por processo, reamostrando 24 pares com reposição em 4.000 replicações (semente 21), deu intervalo percentil de 95% de **−40,44 a +12,89 ms**. A regressão inicial não foi consistente e a incerteza também impede afirmar melhora da cauda. Os tempos absolutos diferem entre sessões. Só comparei políticas dentro de cada sessão.

## Pressão variável no mesmo processo

O ensaio `scratch_pressure_cycles` manteve o dispositivo e o estoque de scratch vivos por 2.400 rodadas por modo. Na adaptativa, 20 ciclos passaram pelos níveis normal, moderado, alto, crítico, alto e moderado, com 20 rodadas por fase. O controle usou a mesma sequência de cópias com a regra convencional. Foram 24.000 MiB copiados e 120 verificações completas de 10 MiB por modo. A pressão foi injetada no alocador. O teste usa a fila D3D12 do host diretamente e não reproduz o sweep de submissão do aplicativo nem esgota a RAM do Windows.

| Métrica no processo contínuo | Convencional | Adaptativa |
|---|---:|---:|
| Duração da execução (s) | 46,18 | 67,46 |
| Tentativas de criar uploads, soma dos deltas de `MADE[0]` | 4.862 | 40.862 |
| Pico de private bytes (MiB) | 294,6 | 294,8 |
| Private bytes na última rodada (MiB) | 275,8 | 276,5 |
| Mediana de tentativas por rodada nos períodos equivalentes à pressão alta/crítica | 2 | 32 |
| Scratch por rodada nos períodos equivalentes à pressão alta/crítica (MiB) | 136 | 16 |

No modo adaptativo, o P99 da rodada nos quatro níveis foi 30,44 / 26,48 / 35,93 / 36,14 ms, respectivamente. O P99 convencional no processo inteiro foi 23,50 ms. Esta comparação prolongada tem um processo por modo. Os tempos precisam de replicação. O estoque reutiliza chunks de tamanho exato e pode reter chunks grandes depois de uma fase normal. Isso é compatível com a coexistência de scratch ativo pequeno, criação repetida de uploads e pico privado alto. O teste de scratch não mede quanto o sweep liberaria sob pressão real de RAM. Os 46–67 segundos cobrem trocas repetidas de fase. Uma sessão interativa longa permanece pendente.

## Latência e justiça do staging

No teste de rajada finita, 32 pedidos de 32 MiB chegaram juntos e as peças voltaram imediatamente à quarentena. A política convencional admitiu todos no instante inicial usando 16 blocos. Em pressão alta, a adaptativa usou um bloco e admitiu dois pedidos por janela de 2,5 s, com tentativas em ordem de chegada a cada vencimento. P50, P95 e máximo da espera simulada foram **17,5 / 37,5 / 37,5 s**, contra zero no controle. O número de 37,5 s depende de a rajada parar e dessa ordem de tentativa.

No teste adversarial novo, a cada vencimento, dois recém-chegados obtiveram as duas metades do bloco antes da tentativa do pedido pendente. Ao longo de 241 instantes, 482 pedidos novos entraram e o pedido pendente foi adiado 241 vezes. Após **600 s simulados** ainda esperava. Relaxar a pressão permitiu sua admissão naquele mesmo instante. O pool processa os pedidos na ordem em que chegam à função, sem guardar idade ou reservar espaço para quem foi adiado.

Na fila de descritores, `Due::ordered` prioriza as revisitas e intercala novos e antigos entre os itens frescos. Em `draw.rs`, um adiamento pode interromper a passagem com o slot ainda pendente. Essas regras permitem nova tentativa, mas não fornecem prazo máximo. O teste adversarial demonstra starvation possível no alocador. A frequência percebida em cena e o tempo entre um adiamento e o primeiro uso obrigatório continuam sem medição. Liberar peças ainda em quarentena para acelerar o teste comprometeria o contrato de reutilização.

## E_OUTOFMEMORY e integridade gráfica

- O retry só acontece após E_OUTOFMEMORY e liberação de capacidade ociosa. No teste de recuperação, a primeira tentativa falha por injeção, a recuperação simulada informa 4 KiB e a segunda cria um readback D3D12 real. Uma ocorrência é reportada, o estado da gravação fica válido e a lista fecha e passa por submissão síncrona.
- Em pressão persistente, a gravação adaptativa guarda o primeiro HRESULT obrigatório. O teste concorrente verifica uma chamada à alocação por gravação inválida e volta a aceitar trabalho após Reset. O teste em subprocesso fecha uma gravação com OOM injetado e chama a submissão interna. O callback fatal exclusivo desse teste verifica o diagnóstico com HRESULT `0x8007000e` e encerra apenas o filho com código 86. A guarda em `Host::submit` ocorre antes da execução na fila. Submissões síncronas e tardias passam por essa guarda. A injeção exerceu o caminho síncrono.
- O risco de encerramento continua presente quando o chamador ignora a falha de Close ou uma gravação inválida chega pela tradução assíncrona. A proteção se aplica aos caminhos obrigatórios que registram o HRESULT. No modo convencional, `required` não marca a gravação pelo mecanismo novo. A recomendação de opt-in para a política de memória exige manter visível essa diferença de tratamento de erro.
- O teste de transferência com fence bloqueada verifica todos os bytes de 320 KiB após o sinal. Em teste gráfico independente, dois draws sintéticos em alvo RGBA de 4 × 4 verificaram via readback o primeiro componente do pixel: 0 com a profundidade rejeitada, 255 com a profundidade aceita. O teste passou nos dois modos na RTX. Essa amostra cobre o contrato de profundidade e a submissão de listas válidas. Streaming visual de materiais sob pressão continua pendente.

## Testes automatizados e release

A suíte serial do workspace passou com 1.140 testes aprovados e 51 ignorados, contando cada teste uma vez. A suíte de GPU contribuiu com 468 aprovados e 38 ignorados. Em execução separada com `diagnostics`, foram 521 aprovados e 38 ignorados. Os benchmarks marcados como ignorados por padrão foram executados explicitamente. A compilação offline de `victory` em release terminou com o aviso do linker MSVC sobre a criação da biblioteca de importação. O executável está em `target/release/victory.exe`.

## Reprodução e decisão

Usar processos novos com `VICTORY_ADAPTER=RTX` e `VICTORY_ADAPTIVE_MEMORY=0` ou `1`. A versão local da Etapa 02 ativa o modo adaptativo quando a variável está ausente. Para selecionar a convencional no build atual, definir explicitamente `0` antes de iniciar. Os ensaios usam o perfil de teste do Cargo.

```powershell
cargo test --offline --locked -p victory-gpu --lib scratch_allocation_comparison -- --ignored --nocapture --test-threads=1
cargo test --offline --locked -p victory-gpu --lib scratch_pressure_cycles -- --ignored --nocapture --test-threads=1
cargo test --offline --locked -p victory-gpu --lib depth_bounds_pipeline_loads_and_filters_draws -- --nocapture --test-threads=1
```

Os dados brutos locais estão em `target/etapa021-pair-<par>-<modo>.log` e `target/etapa021-scratch_pressure_cycles-<modo>.log`. Para decidir a ativação padrão, faltam uma cena autorizada reproduzível com pressão natural, latência por slot até a textura visível, FPS e frame times P95/P99, estabilidade durante uma sessão longa, teste de falha na tradução assíncrona e uma segunda configuração de memória. A primeira medição deve registrar também criações de upload e memória livre no estoque por tamanho durante a transição entre níveis.
