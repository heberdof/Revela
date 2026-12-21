# 0001 O Revela é escrito do zero

Data: 2026-12-20
Status: aceita

## Contexto

Outros editores de fotos mostram ideias boas: o que um editor faz, o fluxo das telas, a ordem das etapas do processamento. O código, as constantes, os nomes e os textos deles são obra de outras pessoas.

## Decisão

- O Revela toma de outros programas só ideias. Não copia código, shader, número (constantes, valores de looks e de predefinições), nome próprio nem texto.
- Cada número do Revela diz de onde veio: um padrão público (Rec. 709, Rec. 2020, sRGB, OKLab, ICC), a literatura, uma medida nossa ou um ajuste no olho aprovado na revisão.
- Bibliotecas de licença compatível são usadas como dependência, com o aviso da licença (o FlashRaw, MIT ou Apache-2.0).

## Consequências

Os 28 looks, as constantes do tom e da cor e os textos são feitos do zero.
