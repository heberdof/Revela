# 0005 FlashRaw nativo como único decodificador RAW

Data: 2026-12-20
Status: aceita (Q12)

## Contexto

A crate `flashraw` (MIT ou Apache-2.0) está publicada (o README dá `flashraw = "0.7"`). Ela abre os cabeçalhos sem ler tudo, entrega a prévia embutida e decodifica para saídas lineares em meia precisão. O núcleo é Rust puro.

## Decisão

- Só `flashraw`, na versão publicada mais nova ao começar o código, presa no `Cargo.lock`, conferida na lista do RustSec antes de cada versão.
- Sem LibRaw nem RawSpeed na v0.1.
- Um RAW que não pode ser revelado mostra a prévia JPEG embutida, só para ver, com aviso claro do motivo.
- As saídas lineares chegam na orientação do sensor; o Revela orienta na GPU.

## Alternativas

| Alternativa | Por que não |
|---|---|
| LibRaw como reserva | C, LGPL, outra cadeia de cor; dobra o que testar. |
| Escrever o decodificador | Fora de escala. |

## Consequências

As 26 extensões do pedido são conferidas com arquivos reais antes da v0.1 (MEF e GPR em especial). Uma câmera nova depende de nova versão do FlashRaw.
