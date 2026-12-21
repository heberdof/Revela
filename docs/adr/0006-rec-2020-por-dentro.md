# 0006 Rec. 2020 linear por dentro, sRGB na saída da v0.1

Data: 2026-12-20
Status: aceita (Q14)

## Contexto

Um RAW tem cores que não cabem no sRGB. Se o processamento corta essas cores cedo, o que vem depois (saturação, matiz, looks) trabalha sobre cor já perdida.

## Decisão

- Espaço de trabalho: Rec. 2020 linear, em meia precisão (`Rgba16Float`).
- Luminância e OKLab calculados para as primárias do Rec. 2020 a partir das fórmulas públicas (matrizes derivadas, não copiadas).
- Tela e exportação da v0.1 em sRGB, com corte suave do que não cabe.
- Display P3, Adobe RGB e perfil ICC do monitor depois.

## Alternativas

| Alternativa | Por que não |
|---|---|
| Rec. 709/sRGB linear por dentro | Corta cor do RAW antes das etapas de cor; mudar depois mexe em todos os looks. |
| Display P3 por dentro | Menos largo que o Rec. 2020, sem ganho de simplicidade. |

## Consequências

Os 28 looks são desenhados em Rec. 2020; trocar o espaço de trabalho depois invalida os looks. O corte suave para sRGB é uma etapa própria, testada.
