# Compression datasets (DB 79, JAM-806)

The datasets that `crossdb-compress`'s compression ratios are reported on. They are fetched from pinned commits by
`fetch.sh` into `vendor/` (git-ignored, never committed) and checked against the SHA-256s in `SHA256SUMS`. Approved
by the user on 2026-12-09 (JAM-806, "Build decisions").

```
bash benchmarks/data/fetch.sh
```

## dbtext (strings)

- Source: [cwida/fsst](https://github.com/cwida/fsst) at commit `e638d4cf8c26129d73c242a4127b42b975de5b63`, directory
  `paper/dbtext/`: 23 files, one string per line.
- Licence: the repository's licence, MIT, "Copyright (c) 2018-2020, CWI, TU Munich, FSU Jena"
  ([LICENSE](https://github.com/cwida/fsst/blob/e638d4cf8c26129d73c242a4127b42b975de5b63/LICENSE)).
- Origin, as the repository states it (`paper/README`): "a new compression test corpus, consisting of various
  textual database columns". It is the corpus of the FSST paper (Boncz, Neumann and Leis, "FSST: Fast Random Access
  String Compression", PVLDB 13(11), 2020).

## ALP samples (doubles)

- Source: [cwida/ALP](https://github.com/cwida/ALP) at commit `31ca0ed11c93c99d3f5b5c30e01a3e1c3832d3ce`, directory
  `data/1_rg_data_sample/`: 5 files, each 1,048,576 bytes, 131,072 little-endian IEEE 754 binary64 values.
- Licence: the repository's licence, MIT, "Copyright (c) 2023 CWI, Azim Afroozeh, Leonardo Xavier Kuffo Rivero"
  ([LICENSE](https://github.com/cwida/ALP/blob/31ca0ed11c93c99d3f5b5c30e01a3e1c3832d3ce/LICENSE)).
- Origin of each, as the repository states it (`data/datasets_transformer.ipynb`, which builds the files) and the ALP
  paper names it (Afroozeh, Kuffó and Boncz, "ALP: Adaptive Lossless floating-Point Compression", SIGMOD 2024,
  Table 2):

| File | Paper name | Origin stated by the repository |
| -- | -- | -- |
| `bitcoin_transactions_f_tw.bin` | Blockchain-tr | https://gz.blockchair.com/bitcoin/transactions/ |
| `city_temperature_f_tw.bin` | City-Temp | https://www.kaggle.com/datasets/sudalairajkumar/daily-temperature-of-major-cities |
| `food_prices_tw.bin` | Food-prices | https://data.humdata.org/dataset/wfp-food-prices |
| `gov26_tw.bin` | Gov/26 | https://homepages.cwi.nl/~boncz/PublicBIbenchmark/CommonGovernment/ |
| `nyc29_tw.bin` | NYC/29 | https://homepages.cwi.nl/~boncz/PublicBIbenchmark/NYC/ |

The upstream sources' own terms are not restated here: the files are used as the ALP repository publishes them,
under its licence, and are never committed to this repository.
