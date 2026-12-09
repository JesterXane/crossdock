# CrossDB pinned data

Published standards data that CrossDB reads at generation and test time (CLAUDE.md rule 12, Data). Every file is kept byte for byte as published: never edit one. Files over 1 MB are stored in Git LFS (`.gitattributes`). Added by DB 24 (JAM-751) on 2026-12-08.

To upgrade, add a sibling version directory (for example `unicode/19.0.0/`) with its own table below; the old directory stays so a collation version change can be checked against it.

## Licences

- `unicode/18.0.0/`: Unicode License v3, `unicode/18.0.0/license.txt`, fetched from https://www.unicode.org/license.txt. The Unicode terms of use (https://www.unicode.org/copyright.html, section 3.3) apply it to all Unicode Data Files under https://www.unicode.org/Public/.
- `cldr/49/`: Unicode License v3, `cldr/49/LICENSE`, the `LICENSE` file of the CLDR repository at tag `release-49`.
- `nist-cavp/`: works of the U.S. Government, published by NIST; under 17 U.S.C. 105 they are not subject to copyright in the United States (NIST's copyright statement: https://www.nist.gov/oism/copyrights). No licence file is needed.
- `rfc/rfc8032.txt`: the text of RFC 8032, kept whole and unchanged, under the IETF Trust's Legal Provisions Relating to IETF Documents (https://trustee.ietf.org/license-info), which allow copying an RFC in its entirety.
- `wycheproof/`: Apache License 2.0, `wycheproof/LICENSE`, the `LICENSE` file of the Wycheproof repository at the pinned commit.

## Unicode 18.0.0

Released 2026-09-16 (https://www.unicode.org/versions/Unicode18.0.0/). Sources: `ucd/` from https://www.unicode.org/Public/18.0.0/ucd/ and `uca/` from https://www.unicode.org/Public/18.0.0/uca/ (UTS 10 revision 55; the `CollationTest_*.txt` files are extracted, unchanged, from `CollationTest.zip` in that directory). Fetched 2026-12-08.

| File | Bytes | SHA-256 |
| -- | --: | -- |
| `unicode/18.0.0/license.txt` | 1995 | `e7a93b009565cfce55919a381437ac4db883e9da2126fa28b91d12732bc53d96` |
| `unicode/18.0.0/uca/CollationTest_NON_IGNORABLE.txt` | 18962565 | `86127b4008ab6f0d275d1a779bc3148363b4153388f1b65058074323f41b58fb` |
| `unicode/18.0.0/uca/CollationTest_SHIFTED.txt` | 19732416 | `769e6efbc8fb6fbfd500b57d28c329bb5d381e495553b86b19e744819c523f13` |
| `unicode/18.0.0/uca/ReadMe.txt` | 386 | `0a77ab64da0b7f3576be49672cc9ebff4d4f4a3cf6148a816413690efe338b07` |
| `unicode/18.0.0/uca/allkeys.txt` | 2350263 | `9b7539f54715e9b9f6686eee87fd846185e689eef7f182ac23fd5eae1eca5814` |
| `unicode/18.0.0/ucd/CaseFolding.txt` | 88776 | `a004797658a457bec4dc11683e39f69249ea3b595b752dbea6721c4c9f587b0d` |
| `unicode/18.0.0/ucd/CompositionExclusions.txt` | 9007 | `c759b100e9ae8960ae6b50fc5765950a7581fd9f30d4ef95f68f25a6d97e818e` |
| `unicode/18.0.0/ucd/DerivedCoreProperties.txt` | 1159889 | `09c928886a178fcafd93c29e4bd59073a058e5a100b716d425cb563ab50f68c9` |
| `unicode/18.0.0/ucd/DerivedNormalizationProps.txt` | 1396877 | `98ac7f67d985fe781e317f6182e885e94cabb0c314769e6dd73e48b226931ccd` |
| `unicode/18.0.0/ucd/NormalizationTest.txt` | 2863708 | `25a50d816764b04abfb4a646d3eb2b2a803284c3873d9a06757b94fe4513dde3` |
| `unicode/18.0.0/ucd/PropList.txt` | 149040 | `f438f532e8737bb8a2702126cdf9c4af5e357c58c7acf9d9eb2fc7c1a1d955d6` |
| `unicode/18.0.0/ucd/ReadMe.txt` | 729 | `b0ea442f29dee90584aacd3665a6e1ce87ffc917a4d31f34e1916d2d6f7f9205` |
| `unicode/18.0.0/ucd/Scripts.txt` | 196089 | `0071fd81b6aeae25f6e8bce8efec3066a6476a91b49bdb2f52dc76e817862a6a` |
| `unicode/18.0.0/ucd/SpecialCasing.txt` | 17422 | `8538dea57c184f1ef3783885ea79677b10f6efa06423717157e63712f14d1ad2` |
| `unicode/18.0.0/ucd/UnicodeData.txt` | 2243593 | `0736451de439ae7baf1425136617da495e09ee5afbe6e394374db7009ea08950` |
| `unicode/18.0.0/ucd/auxiliary/GraphemeBreakProperty.txt` | 100009 | `0839dcb79e4ac639ecd538b1abf7c9d22e3f9dd265b7e182d33627aa4d75b45a` |
| `unicode/18.0.0/ucd/auxiliary/GraphemeBreakTest.txt` | 137090 | `b0cf047ee94485bbdc846de2b902f5f8a815f6b674f9d04223cddadd91c9df31` |
| `unicode/18.0.0/ucd/auxiliary/SentenceBreakProperty.txt` | 225913 | `0ac10c9d6dca3b33ac695ff0968f26356465a51626950c463b3dce8fa07e61cc` |
| `unicode/18.0.0/ucd/auxiliary/SentenceBreakTest.txt` | 87946 | `84ca7516e7bd1203ab7e8d888ae77f0a0af0a254d10e09a2847000588848885c` |
| `unicode/18.0.0/ucd/auxiliary/WordBreakProperty.txt` | 116210 | `8dbfa17063e11084201f33c3e76d485d3b9166930c71db8e39ed1c9234171aec` |
| `unicode/18.0.0/ucd/auxiliary/WordBreakTest.txt` | 322136 | `3dd70c071781276067c680d87303f60434adce7b067bd063194af374edad86a5` |
| `unicode/18.0.0/ucd/emoji/emoji-data.txt` | 108719 | `80d00f8e616a0ef27fd6b8de3b758c06383b5d917e2977709578e68baf733bf1` |

## CLDR 49

Released 2026-10-22 (https://cldr.unicode.org/index/downloads). Source: https://github.com/unicode-org/cldr at tag `release-49`, raw files from `https://raw.githubusercontent.com/unicode-org/cldr/release-49/<path>`. CLDR 49's root collation data is built on UCA 18.0.0 and UCD 18.0.0 (the header of `common/uca/allkeys_CLDR.txt`). Fetched 2026-12-08.

- `common/collation/`: the tailorings that ship (DB 24: de, da, nb, no, sv, fr, es, pl, cs, tr) and `root.xml`, plus the two region files CLDR 49 has for these languages: `de_AT.xml` (its own phonebook tailoring, shipped) and `fr_CA.xml` (`[backwards 2]`, which DB 24 does not support, so `fr-CA` is rejected; the generator reads the file to decide this). `nb` has no rules of its own; its parent locale is `no` (`common/supplemental/supplementalData.xml`, `<parentLocale parent="no" locales="nb nn no_NO"/>`).
- `common/uca/`: CLDR root collation (`allkeys_CLDR.txt`) and its conformance files.
- `common/main/`: locale data, used only for its exemplar characters, by the benchmark workload generator.
- `common/bcp47/collation.xml`: the valid values of the BCP 47 `-u-` collation keys (`co`, `ka`, `kb`, `kc`, `kf`, `kh`, `kk`, `kn`, `kr`, `ks`, `kv`, `vt`), used to validate collation names.
- `common/supplemental/supplementalData.xml`: parent locales.
- `common/supplemental/supplementalMetadata.xml`: region aliases (`territoryAlias`), used to canonicalize the region of a collation name (UTS 35 Part 1, Annex C). Fetched 2026-12-09.
- `common/supplemental/likelySubtags.xml`: the likely region of each shipped language, used to choose among several replacement regions of an alias (UTS 35 Part 1, Annex C, "territory exception"). Fetched 2026-12-09.
- `common/validity/region.xml`: the valid region subtags (UTS 35 Part 1, "Validity Data"); a collation name with a region not listed there is rejected. Fetched 2026-12-09.

CLDR 49 has no collation files for these languages' regions besides `de_AT.xml` and `fr_CA.xml`: checked against the listing of `common/collation/` at tag `release-49` (`gh api "repos/unicode-org/cldr/contents/common/collation?ref=release-49"`, 2026-12-09). So every region of a shipped language inherits from one of the pinned files.

| File | Bytes | SHA-256 |
| -- | --: | -- |
| `cldr/49/LICENSE` | 3193 | `65eb33419e22a297550a811b5b535f5e532f9a7e0114b516c0ea18afd53c3804` |
| `cldr/49/common/bcp47/collation.xml` | 7513 | `2fa8fef733069c4651a5c60c85cb38ba09a07151d71b9b148d9372eff28a4d42` |
| `cldr/49/common/collation/cs.xml` | 911 | `2363aadf2c327e185feb53f0fba142a9ba0f4283b311cb10c1bf561fe72e9df4` |
| `cldr/49/common/collation/da.xml` | 914 | `80894c9e6343878d55d4eb710a71d32c8fcbaa9245f731235f5e9cc09dcfd780` |
| `cldr/49/common/collation/de.xml` | 3557 | `81c4992984f284f771c449a761926bf15e90e1f133b47a1a695df8096cb7871e` |
| `cldr/49/common/collation/de_AT.xml` | 640 | `944f7960d5dd7a804bf63e386a56ed65362da5387f8c693540f4fc6da2ae4d7f` |
| `cldr/49/common/collation/es.xml` | 1042 | `ab7b5b8066379ed64830805a231eac31f306c949f30d4ab39c665ab86b9b89cf` |
| `cldr/49/common/collation/fr.xml` | 462 | `83b3845b05f085437f86eeecbcf4a0dd714877f30fb38893b4aad7d10fa0241d` |
| `cldr/49/common/collation/fr_CA.xml` | 545 | `e7d7a78410f69eafa175d6d14f420ded883026db18b56d703f215daa8dac6012` |
| `cldr/49/common/collation/nb.xml` | 502 | `25b6c7f1c595dccde9e4d29b0db8f341c0b1c04b5a16be9441b068fd2889eb89` |
| `cldr/49/common/collation/no.xml` | 825 | `63925030342304241e4894e01dc6024c0660e12eb91ad28edc07db43deef0dfd` |
| `cldr/49/common/collation/pl.xml` | 698 | `95572733e421057fed29a5c4cce9ec324834e99f38794212745bbdcdeb296e80` |
| `cldr/49/common/collation/root.xml` | 52964 | `1e41099d7d5b99d20b47726e86d9412600325373798b25f146fff3e278ff1a4e` |
| `cldr/49/common/collation/sv.xml` | 1135 | `e1f1ba79ec79ee120f462e3883c995db6e45720cb3f77d3806fee0d6b8455ec5` |
| `cldr/49/common/collation/tr.xml` | 763 | `bff7380d10e9bbdce5b2bd2eb6cfcf9653c6d91b747a6f20c7beba77af1429a0` |
| `cldr/49/common/main/cs.xml` | 1035351 | `8fb797e1e43178100a9cf539e68fbbe78a71e10bd64e823c70563f0e2102a727` |
| `cldr/49/common/main/da.xml` | 493949 | `d7dd5ff80b2154cc93b270f5ba50dc82a4ca0f63b8225718cee78b0b891b576e` |
| `cldr/49/common/main/de.xml` | 625688 | `e5289a46e85cd2384660eeac0f1665a9aa90299f4e6c2864ec138402c0fff632` |
| `cldr/49/common/main/es.xml` | 499185 | `85eb95dea0f020b13f7f615b09c86ebe568d71fd71f59c3720e23a65b9cddf50` |
| `cldr/49/common/main/fr.xml` | 587773 | `7aa6b2f783d3223fb7e8fd1b4e0f3782d9731f2f91f829e93747e20ac7b3c268` |
| `cldr/49/common/main/nb.xml` | 434 | `acd29035a2b6dce30ad9cee6fd777626453ffa80c1759fee9b0760e6099039de` |
| `cldr/49/common/main/no.xml` | 818840 | `f86fb14e337eca3cc3b58c96a3681649d54481ee9d5808cbdc9256dd52569bb6` |
| `cldr/49/common/main/pl.xml` | 790927 | `544d6f4bca919d0442ec9cfb285f1bdbe45e151941d18f057088b38feaad78d1` |
| `cldr/49/common/main/root.xml` | 267305 | `7447cc014ec93a1425a2ab51e3d2b5cc48e6865c95350caa0fca36cbebcc93e6` |
| `cldr/49/common/main/sv.xml` | 559373 | `e5eff098ff812aa897b67394132ae1319b923dc3cab5bb41f2d6f44552ba35d0` |
| `cldr/49/common/main/tr.xml` | 492155 | `5193729c7cc9e12034f8ad405ca1a58f5c558f44f1e9ce8c7246b65dfda30ad4` |
| `cldr/49/common/supplemental/supplementalData.xml` | 394860 | `745150ec1408d50e1a272b65654a5dd645f3e60f5cc2898b576f725b28538d1a` |
| `cldr/49/common/supplemental/likelySubtags.xml` | 928588 | `114019e183cffd98262c8c137d40d215124f80d9ba474a594d6ffa1b551b0a96` |
| `cldr/49/common/supplemental/supplementalMetadata.xml` | 179885 | `b06614fc2c9aab3b9a9f7e8bf9328f4f7a95d89b2d2dbb300d0caff0f885c164` |
| `cldr/49/common/validity/region.xml` | 1905 | `e751e0eedd46b52c38f3cdb72b0fab61ac8b48e052e8b28ba74b6ac26c4c8cb1` |
| `cldr/49/common/uca/CollationTest_CLDR_NON_IGNORABLE.txt` | 18782901 | `950b89cb252015170530fde6a3f4fcc1a61f8f650ed5664ac41e3a514481616e` |
| `cldr/49/common/uca/CollationTest_CLDR_SHIFTED.txt` | 20125897 | `e0d088ef65ed9eaefb4b49250a59d8b205ee495369469915c1797021634d65d7` |
| `cldr/49/common/uca/README.md` | 366 | `4b9c9539a5b51d3be639542ece3a434dd5cbbd78287a512f525340100be033ed` |
| `cldr/49/common/uca/allkeys_CLDR.txt` | 2349368 | `cd5bc1048dfb692f0be1944f368905ea9651356dabb9e082cee713ee820cd39d` |

## NIST CAVP: SHA-512

The SHA-512 response files of NIST's Secure Hash Algorithm Validation System (SHAVS), the official conformance vectors for FIPS 180-4 (CLAUDE.md rule 19). Added by ARCH 59 (JAM-727, user-approved 2026-12-09) for `crossdb-crypto`'s SHA-512. Source: `shabytetestvectors.zip` (SHA-256 `929ef80b7b3418aca026643f6f248815913b60e01741a44bba9e118067f4c9b8`) from https://csrc.nist.gov/CSRC/media/Projects/Cryptographic-Algorithm-Validation-Program/documents/shs/shabytetestvectors.zip, linked from https://csrc.nist.gov/projects/cryptographic-algorithm-validation-program/secure-hashing. The three files are extracted from it unchanged. Fetched 2026-12-09.

| File | Bytes | SHA-256 |
| -- | --: | -- |
| `nist-cavp/shs/SHA512LongMsg.rsp` | 1687845 | `b1f3f05d5c209777954d49521d7ea1349447c36a0c52849e044bc397a27dd410` |
| `nist-cavp/shs/SHA512Monte.rsp` | 15215 | `8ca78659286c2f01667a98fc7accd32fc171ae7b24ac00f1a8ce6b77770247fa` |
| `nist-cavp/shs/SHA512ShortMsg.rsp` | 36800 | `e53a36c03609e5a3e3cc4b6e117a499db7864c23ec825c6cec99503a45f40764` |

## RFC 8032

The text of RFC 8032, "Edwards-Curve Digital Signature Algorithm (EdDSA)", whose section 7.1 holds the Ed25519 test vectors (CLAUDE.md rule 19). `crossdb-crypto`'s `tests/ed25519_rfc8032.rs` reads them from this text. Added by ARCH 59 (JAM-727, user-approved 2026-12-09). Source: https://www.rfc-editor.org/rfc/rfc8032.txt. Fetched 2026-12-09.

| File | Bytes | SHA-256 |
| -- | --: | -- |
| `rfc/rfc8032.txt` | 103210 | `ed63657ff389301282b169b0abde9b5dd2c7e4d524fdfa5da6ff3094fc93c4c3` |

## Project Wycheproof: Ed25519

`testvectors_v1/ed25519_test.json` and `LICENSE` from https://github.com/C2SP/wycheproof at commit `c0cfeee0654850a5f407628a00381e6e685227cd`: 210 verification cases (117 valid, 64 invalid, 29 acceptable). Added by ARCH 59 (JAM-727, user-approved 2026-12-09). Fetched 2026-12-09.

| File | Bytes | SHA-256 |
| -- | --: | -- |
| `wycheproof/LICENSE` | 11357 | `58d1e17ffe5109a7ae296caafcadfdbe6a7d176f0bc4ab01e12a689b0499d8bd` |
| `wycheproof/ed25519_test.json` | 172628 | `ea80ffebac085e21cb9d3e903e7fa2b448d96702da5b31f061d0b83b430b74b3` |
