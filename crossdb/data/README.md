# CrossDB pinned data

Published standards data that CrossDB reads at generation and test time (CLAUDE.md rule 12, Data). Every file is kept byte for byte as published: never edit one. Files over 1 MB are stored in Git LFS (`.gitattributes`). Added by DB 24 (JAM-751) on 2026-12-08.

To upgrade, add a sibling version directory (for example `unicode/19.0.0/`) with its own table below; the old directory stays so a collation version change can be checked against it.

## Licences

- `unicode/18.0.0/`: Unicode License v3, `unicode/18.0.0/license.txt`, fetched from https://www.unicode.org/license.txt. The Unicode terms of use (https://www.unicode.org/copyright.html, section 3.3) apply it to all Unicode Data Files under https://www.unicode.org/Public/.
- `unicode/17.0.0/`: Unicode License v3, `unicode/17.0.0/license.txt`, fetched from https://www.unicode.org/license.txt (byte for byte the same file as 18.0.0's).
- `cldr/49/`: Unicode License v3, `cldr/49/LICENSE`, the `LICENSE` file of the CLDR repository at tag `release-49`.
- `icu/79.1/`: Unicode License v3, `icu/79.1/LICENSE`, the `LICENSE` file of the ICU repository at tag `release-79.1`.
- `tz/2026f/`: public domain, `tz/2026f/LICENSE` ("all files in the tz code and data (including this LICENSE file) are in the public domain"; the BSD-licensed files it names are not pinned).
- `nist-cavp/`: works of the U.S. Government, published by NIST; under 17 U.S.C. 105 they are not subject to copyright in the United States (NIST's copyright statement: https://www.nist.gov/oism/copyrights). No licence file is needed.
- `rfc/rfc8032.txt`: the text of RFC 8032, kept whole and unchanged, under the IETF Trust's Legal Provisions Relating to IETF Documents (https://trustee.ietf.org/license-info), which allow copying an RFC in its entirety.
- `wycheproof/`: Apache License 2.0, `wycheproof/LICENSE`, the `LICENSE` file of the Wycheproof repository at the pinned commit.
- `libc-test/63e36e9/`: the MIT licence in `libc-test/63e36e9/COPYRIGHT`, the `COPYRIGHT` file of the libc-test repository at the pinned commit. The `ucb/` files are also under Sun Microsystems' notice at the top of each file (free to copy and distribute, not for a fee beyond media costs, the notice kept), which the files carry unchanged. libc-test's `crlibm/` vectors are GPL v2 and are not pinned (JAM-745 decision 109).
- `json-schema-test-suite/c03f61e/`: MIT licence, `json-schema-test-suite/c03f61e/LICENSE`, the `LICENSE` file of the JSON-Schema-Test-Suite repository at the pinned commit.
- `json-schema/2020-12/`: BSD 3-clause (chosen from BSD 3-clause or AFL 3.0), `json-schema/2020-12/LICENSE`; reproduced in `crossdb/NOTICE` because these files ship.
- `test262/e4a5a93/`: Ecma International's BSD licence for Test262, `test262/e4a5a93/LICENSE`, the `LICENSE` file of the test262 repository at the pinned commit.

## Unicode 18.0.0

Released 2026-09-16 (https://www.unicode.org/versions/Unicode18.0.0/). Sources: `ucd/` from https://www.unicode.org/Public/18.0.0/ucd/ and `uca/` from https://www.unicode.org/Public/18.0.0/uca/ (UTS 10 revision 55; the `CollationTest_*.txt` files are extracted, unchanged, from `CollationTest.zip` in that directory). Fetched 2026-12-08, except `ucd/Blocks.txt`, fetched 2026-12-12 by DB 41 (JAM-768) for regular expression block names, and `ucd/PropertyAliases.txt`, `ucd/PropertyValueAliases.txt`, `ucd/ScriptExtensions.txt` and `ucd/extracted/DerivedBinaryProperties.txt`, fetched 2026-12-13 by DB 18 (JAM-745) for the ECMA-262 regular expressions' property escapes, and `ucd/extracted/DerivedGeneralCategory.txt`, fetched 2026-12-13 by DB 18 for the test262 runner (below).

| File | Bytes | SHA-256 |
| -- | --: | -- |
| `unicode/18.0.0/license.txt` | 1995 | `e7a93b009565cfce55919a381437ac4db883e9da2126fa28b91d12732bc53d96` |
| `unicode/18.0.0/uca/CollationTest_NON_IGNORABLE.txt` | 18962565 | `86127b4008ab6f0d275d1a779bc3148363b4153388f1b65058074323f41b58fb` |
| `unicode/18.0.0/uca/CollationTest_SHIFTED.txt` | 19732416 | `769e6efbc8fb6fbfd500b57d28c329bb5d381e495553b86b19e744819c523f13` |
| `unicode/18.0.0/uca/ReadMe.txt` | 386 | `0a77ab64da0b7f3576be49672cc9ebff4d4f4a3cf6148a816413690efe338b07` |
| `unicode/18.0.0/uca/allkeys.txt` | 2350263 | `9b7539f54715e9b9f6686eee87fd846185e689eef7f182ac23fd5eae1eca5814` |
| `unicode/18.0.0/ucd/Blocks.txt` | 11906 | `a58f8d322f3c5e254f9f97b1cbf76a454a7e02de6ac35619a5e4f27aaabfd553` |
| `unicode/18.0.0/ucd/CaseFolding.txt` | 88776 | `a004797658a457bec4dc11683e39f69249ea3b595b752dbea6721c4c9f587b0d` |
| `unicode/18.0.0/ucd/CompositionExclusions.txt` | 9007 | `c759b100e9ae8960ae6b50fc5765950a7581fd9f30d4ef95f68f25a6d97e818e` |
| `unicode/18.0.0/ucd/DerivedCoreProperties.txt` | 1159889 | `09c928886a178fcafd93c29e4bd59073a058e5a100b716d425cb563ab50f68c9` |
| `unicode/18.0.0/ucd/DerivedNormalizationProps.txt` | 1396877 | `98ac7f67d985fe781e317f6182e885e94cabb0c314769e6dd73e48b226931ccd` |
| `unicode/18.0.0/ucd/NormalizationTest.txt` | 2863708 | `25a50d816764b04abfb4a646d3eb2b2a803284c3873d9a06757b94fe4513dde3` |
| `unicode/18.0.0/ucd/PropList.txt` | 149040 | `f438f532e8737bb8a2702126cdf9c4af5e357c58c7acf9d9eb2fc7c1a1d955d6` |
| `unicode/18.0.0/ucd/PropertyAliases.txt` | 9900 | `83b8df695f9da543dba02b0be2b8bd72f0b52836ad264be113c6d285021ef025` |
| `unicode/18.0.0/ucd/PropertyValueAliases.txt` | 83536 | `06c4c8eaf7b0bf34abe73b113da1215bd784ac254d4c223600b90267caa4bbbd` |
| `unicode/18.0.0/ucd/ReadMe.txt` | 729 | `b0ea442f29dee90584aacd3665a6e1ce87ffc917a4d31f34e1916d2d6f7f9205` |
| `unicode/18.0.0/ucd/ScriptExtensions.txt` | 21145 | `5c9d34a922f687726f2a8bcf57d49f905987e51f1b21b58c95a00fbe255cec23` |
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
| `unicode/18.0.0/ucd/extracted/DerivedBinaryProperties.txt` | 18081 | `f4336d325727d94c31f06b660488f5213a5b6f6cf8bb55b090f87bac704805a5` |
| `unicode/18.0.0/ucd/extracted/DerivedGeneralCategory.txt` | 282143 | `d6b151d2d40ee9b1876d26f417980f45ffae47b6055ccf7203cb31f07a030f94` |

## Unicode 17.0.0 (test only)

Released 2025-09-09 (https://www.unicode.org/versions/Unicode17.0.0/). Source: `ucd/` from https://www.unicode.org/Public/17.0.0/ucd/, fetched 2026-12-13 by DB 18 (JAM-745, decision 221). Nothing CrossDB ships is generated from these files. test262's property escape tests (`test262/e4a5a93/`) are generated for Unicode 17.0.0, while CrossDB's tables are Unicode 18.0.0; the runner (`crates/crossdb-exec/tests/test262.rs`) reads these files and the 18.0.0 ones to allow a difference only at a code point whose property value changed between the two versions. Licence: `unicode/17.0.0/license.txt`, the same Unicode License v3 file as 18.0.0's.

| File | Bytes | SHA-256 |
| -- | --: | -- |
| `unicode/17.0.0/license.txt` | 1995 | `e7a93b009565cfce55919a381437ac4db883e9da2126fa28b91d12732bc53d96` |
| `unicode/17.0.0/ucd/DerivedCoreProperties.txt` | 1134783 | `24c7fed1195c482faaefd5c1e7eb821c5ee1fb6de07ecdbaa64b56a99da22c08` |
| `unicode/17.0.0/ucd/DerivedNormalizationProps.txt` | 1377582 | `71fd6a206a2c0cdd41feb6b7f656aa31091db45e9cedc926985d718397f9e488` |
| `unicode/17.0.0/ucd/PropList.txt` | 145465 | `130dcddcaadaf071008bdfce1e7743e04fdfbc910886f017d9f9ac931d8c64dd` |
| `unicode/17.0.0/ucd/PropertyAliases.txt` | 9619 | `4441f573caf952ffece1d7c892e7715bd7136dfc26f96eb6f268bf1e474715fb` |
| `unicode/17.0.0/ucd/PropertyValueAliases.txt` | 81858 | `64e9a5f76f7a1e8b5a47d6a1f9a26522a251208f5276bdfa1559dac7cf2e827a` |
| `unicode/17.0.0/ucd/ReadMe.txt` | 740 | `9fe1a90bd32659d7953616283dc2bffaa165518aae9ace026040c42c559ba606` |
| `unicode/17.0.0/ucd/ScriptExtensions.txt` | 20707 | `ec2107e58825a1586acee8e0911ce18260394ac8b87e535ca325f1ccbeb06bc6` |
| `unicode/17.0.0/ucd/Scripts.txt` | 192460 | `9f5e50d3abaee7d6ce09480f325c706f485ae3240912527e651954d2d6b035bf` |
| `unicode/17.0.0/ucd/emoji/emoji-data.txt` | 107324 | `2cb2bb9455cda83e8481541ecf5b6dfda66a3bb89efa3fa7c5297eccf607b72b` |
| `unicode/17.0.0/ucd/extracted/DerivedBinaryProperties.txt` | 17476 | `13dd09d35a9377e33eb388a01e6581d4bfec6b2685316078c341982fa444071a` |
| `unicode/17.0.0/ucd/extracted/DerivedGeneralCategory.txt` | 277514 | `d62e5bab70ca74f099343f71224fa051cb1fdd61a1ab45c0488c44cfc0b6102e` |

## CLDR 49

Released 2026-10-22 (https://cldr.unicode.org/index/downloads). Source: https://github.com/unicode-org/cldr at tag `release-49`, raw files from `https://raw.githubusercontent.com/unicode-org/cldr/release-49/<path>`. CLDR 49's root collation data is built on UCA 18.0.0 and UCD 18.0.0 (the header of `common/uca/allkeys_CLDR.txt`). Fetched 2026-12-08.

- `common/collation/`: the tailorings that ship (DB 24: de, da, nb, no, sv, fr, es, pl, cs, tr) and `root.xml`, plus the two region files CLDR 49 has for these languages: `de_AT.xml` (its own phonebook tailoring, shipped) and `fr_CA.xml` (`[backwards 2]`, which DB 24 does not support, so `fr-CA` is rejected; the generator reads the file to decide this). `nb` has no rules of its own; its parent locale is `no` (`common/supplemental/supplementalData.xml`, `<parentLocale parent="no" locales="nb nn no_NO"/>`).
- `common/uca/`: CLDR root collation (`allkeys_CLDR.txt`) and its conformance files.
- `common/main/`: locale data, used only for its exemplar characters, by the benchmark workload generator. Every locale CLDR 49 rates "modern" in `common/properties/coverageLevels.txt` (100 locales, fetched 2026-12-09 for spike JAM-942), plus `nb.xml` and `root.xml` from DB 24, and `en_001.xml` and `en_IN.xml`, the parents `hi_Latn` inherits its unstated exemplar sets from (`supplementalData.xml` parentLocales: hi_Latn → en_IN → en_001 → en). All are in Git LFS, whatever their size (user-approved 2026-12-09). CI fetches them with the rest of `crossdb/data/` (`crossdb.yml`), because the corpus tests of `crossdb-unicode-tables` read them.
- `common/properties/coverageLevels.txt`: each locale's coverage level; the corpus generator takes the locales rated `modern`. Fetched 2026-12-09.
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
| `cldr/49/common/main/af.xml` | 413254 | `1c245970275d6c632cdbd30621978383ea210deb795f4a01d685d8f954894aad` |
| `cldr/49/common/main/ak.xml` | 391327 | `f3ed91b1f9f649ee6a439d22f5a7cc7c2172420eab8b4bbbf71cb5ad111c0f44` |
| `cldr/49/common/main/am.xml` | 504644 | `c082ddd6922a73faa7d948027c9124578e1ab3661ef47560977db77c4fee836e` |
| `cldr/49/common/main/ar.xml` | 731318 | `68258620324e96ce3c219598c7676db3f1e97cd45a8dbf21250c8df8822be94c` |
| `cldr/49/common/main/as.xml` | 476717 | `4edc13295aabd977faf814cec86d01810f6adf4812a48e674e7b200373bcf612` |
| `cldr/49/common/main/az.xml` | 456877 | `158be8ae8c7bb51743836de6b5dd668a0408482d2a923acf0f54b24f65da326a` |
| `cldr/49/common/main/be.xml` | 578462 | `c1e0feee8c8a0f5c0b41b25c94cdd68ad5d5683b5e09e24f2a6dfd2c1278632f` |
| `cldr/49/common/main/bg.xml` | 498594 | `5e07257ab1299b7282994c92b693e8496d4b6c11feece5386c5269b0558edc27` |
| `cldr/49/common/main/bn.xml` | 570538 | `b0b0499a915143c37ae589928c555b720c2c3ac87c0befef44b180f3384ab02f` |
| `cldr/49/common/main/bs.xml` | 849124 | `2d2775aedf7239026bde85a473499f32f7b3f9202b33ef1b237abc928b18b0b6` |
| `cldr/49/common/main/ca.xml` | 504589 | `629212aaa51e6a32872757a2266cd5a53fc4900d394b3b74d1fe389b8e62df9b` |
| `cldr/49/common/main/chr.xml` | 441702 | `08302e3bbaba3e3faae9a6ad60feec9978115d10b07aa8c047faad55d559c6fc` |
| `cldr/49/common/main/cs.xml` | 1035351 | `8fb797e1e43178100a9cf539e68fbbe78a71e10bd64e823c70563f0e2102a727` |
| `cldr/49/common/main/cv.xml` | 1211276 | `4b683f9db5315e6c21ad6a2107a5df91ca2392e897bcd3b53ebf86d1b5e5227e` |
| `cldr/49/common/main/cy.xml` | 666958 | `8fdce01139cae98b82ea1c713a1b341aacff77d799d276c4b821307fc1be830e` |
| `cldr/49/common/main/da.xml` | 493949 | `d7dd5ff80b2154cc93b270f5ba50dc82a4ca0f63b8225718cee78b0b891b576e` |
| `cldr/49/common/main/de.xml` | 625688 | `e5289a46e85cd2384660eeac0f1665a9aa90299f4e6c2864ec138402c0fff632` |
| `cldr/49/common/main/dsb.xml` | 503695 | `f911c1bf8e57853db5846de362f01588825db6e19067c095d90fe63c71a7a547` |
| `cldr/49/common/main/el.xml` | 587180 | `b9b4a664a07ca53e841973f3931c05ae2bf8f5681ce7ff9f1b5ca559c218c334` |
| `cldr/49/common/main/en.xml` | 486056 | `f8cbf26964d0e349fc96d9e5a56292edcbaab25c8e64177ca4f111773dfb79cf` |
| `cldr/49/common/main/en_001.xml` | 87294 | `02a4ae24fe45e4d359b382574b4a70a50b3f310cdbba33e30b32fee5d00effbb` |
| `cldr/49/common/main/en_IN.xml` | 457541 | `d8225305f54e23c81dc84bda75b16d34e575321d004a1e5de621d46ff93c4358` |
| `cldr/49/common/main/es.xml` | 499185 | `85eb95dea0f020b13f7f615b09c86ebe568d71fd71f59c3720e23a65b9cddf50` |
| `cldr/49/common/main/et.xml` | 463295 | `5d9576325e08bdc63e18c6137366b071374abab148da5e007165097ca5ab9fab` |
| `cldr/49/common/main/eu.xml` | 793425 | `3f2fc2130296ad9f5350926e992a81e49c580173c6b5585d426608f572ce68c4` |
| `cldr/49/common/main/fa.xml` | 515039 | `bdf831e65d92bfe3691ea1bb80934a9b97df49be3063419326b8b98fc7f87b8d` |
| `cldr/49/common/main/fi.xml` | 585617 | `315f55ee6377545d28e4be1c575b1ba05aed8b2738551400b38f17f5c9ae86f8` |
| `cldr/49/common/main/fil.xml` | 533145 | `5e9378bfdf46af9a55363cd438a38fe5ec460bd62678cbdab2b941281a7ca4b4` |
| `cldr/49/common/main/fr.xml` | 587773 | `7aa6b2f783d3223fb7e8fd1b4e0f3782d9731f2f91f829e93747e20ac7b3c268` |
| `cldr/49/common/main/ga.xml` | 660034 | `6557c704998d00ae499ea240b22a55ef79cfb852e4bba7dd047ac4a7e9444b57` |
| `cldr/49/common/main/gd.xml` | 708451 | `8ceb139384af62c874f8bdec6368b25eb0ed1a6b691d5cc4e25c29621ef6abad` |
| `cldr/49/common/main/gl.xml` | 430272 | `4774747962115de29fb6a0bd9aa5655761bfd1ca17f0b722c35cf88e47f4dba4` |
| `cldr/49/common/main/gu.xml` | 525894 | `c434d3ca5a26e10c663a6e665d87fd68c79391dd1a215f877f0db115b33e631a` |
| `cldr/49/common/main/ha.xml` | 414109 | `5cbcc0f5e3d0edb3e417a3625ede3d89ba4d384c483917ada774e30d0aec001f` |
| `cldr/49/common/main/he.xml` | 656335 | `751c06b1d548f2f12db869efb96a8c01feadf9961740f8c2e1922240ca52bfad` |
| `cldr/49/common/main/hi.xml` | 581549 | `c638f6040f5413994820fdccb5d2bb18227c3806986119dd825d6284145cec7f` |
| `cldr/49/common/main/hi_Latn.xml` | 434237 | `78ca5da5bc0c86f88d46566b68df7ba8f0c7e27e7766712675eeaae5f4f189ac` |
| `cldr/49/common/main/hr.xml` | 644044 | `2b3b3443ae6de9ad303148ad2ece5d99a073a4a2f1bd5fe9647e4ad4afbab413` |
| `cldr/49/common/main/hsb.xml` | 510738 | `0ab924013bd4104f43a695c3479f0391ba50e841308987d2cd2d110ef313723b` |
| `cldr/49/common/main/hu.xml` | 558489 | `e2c07de3d94de8331d8024fd1fa06cd98eb7c5206c88ddb5f2b669e91c48349b` |
| `cldr/49/common/main/hy.xml` | 525259 | `ae92b0b3c44b3d37a6ffc17b303f519bc1f3f2b9cc003e43678cb382df8c27a1` |
| `cldr/49/common/main/id.xml` | 486984 | `3ca7ab10ff06007266cb1800627cce7a4af171e5c12268153f5197ae239ce27a` |
| `cldr/49/common/main/ig.xml` | 376734 | `0b20f6280ac724900a3346f1ad2f29e923203f0313b2d207ebcaed94b244b833` |
| `cldr/49/common/main/is.xml` | 594858 | `0dd15a81419674e9f384835397a742006267e958bab3dc6bdb89a0b2a41a7948` |
| `cldr/49/common/main/it.xml` | 459061 | `a9e8612bd4b80477de74bfac9ad2e86f1d73cf7d4c4bec1b365debb6469cbde8` |
| `cldr/49/common/main/ja.xml` | 517317 | `d42a5c7327f6708cb9f13384ae2b7638ccaeafc17dc80a0a56dfe1491bc21c54` |
| `cldr/49/common/main/jv.xml` | 361855 | `842f952bd867f99dbf755b573d3dcf854c9b82fd851d2b5cd827575ceae1ea94` |
| `cldr/49/common/main/ka.xml` | 520370 | `2bafd1cb40bb21419c1921330feee8d0c1da201b542f82147a0152888fd681c0` |
| `cldr/49/common/main/kk.xml` | 514721 | `d10564f79d2a2fa75e95f8e6c3b7ad7f6f94ad700613581b068ec80d73ce4430` |
| `cldr/49/common/main/kk_Arab.xml` | 485292 | `cb4006241c0e2883da90dc29ee1602f0ee57ddfc09c704e081199b8e0433adb1` |
| `cldr/49/common/main/km.xml` | 426320 | `638aee0e8b811279ac81b2a6705a00e512698f08c70059caa713802d2ff998f0` |
| `cldr/49/common/main/kn.xml` | 701612 | `30272bf69a5f64a32f00bfd73ddaaff106df77c1fc63e8b1b26199440e6c6bc3` |
| `cldr/49/common/main/ko.xml` | 510361 | `b30f1aef13eca1c0067f5155736676cdcdea37b5a1f8e236aaebbf6d18dca8fd` |
| `cldr/49/common/main/kok.xml` | 507349 | `4dede1ac8529d2aac2b1a011ad3397971e4832541a98a631587d7112c8b3f640` |
| `cldr/49/common/main/ky.xml` | 448084 | `6a53ef14393a5e49598f52d76cff22e4611dee4e16ebdf39f01f9aba07beff45` |
| `cldr/49/common/main/lo.xml` | 482937 | `931ab3004921acee5590a73882c56ac55edccef6a47dac7f4a3e4c8ce84b1f59` |
| `cldr/49/common/main/lt.xml` | 843865 | `60f969179eba93afcca8ae8d35575f7f61224f7ba60f0949cf53df33e9de9443` |
| `cldr/49/common/main/lv.xml` | 618464 | `37f6e881e75f3a333c2894eccda52b24d20164f8808829c8e287ee3c67ee1793` |
| `cldr/49/common/main/mk.xml` | 544019 | `53187f25559d2e68a652dbe0ba5b823f14fc69b0b822fb24f1bb984dd1f9150d` |
| `cldr/49/common/main/ml.xml` | 673992 | `cb7683008908343a6148534ba8562be8ea4df4fdd631eb6eac67431360580c5b` |
| `cldr/49/common/main/mn.xml` | 531789 | `6d9255d72006ebdcb17ec0395ca1035e06055c65fcd82387eec7d9122df6ed83` |
| `cldr/49/common/main/mr.xml` | 689658 | `2e81f40925810a6d4db5adaa00ed0849aa1c0c3b6eca24f304d55eec503cfc7e` |
| `cldr/49/common/main/ms.xml` | 472848 | `03a1aad5dad46c227c917d856b23017e3dd19071a7309f9ab0430619f8ab2c22` |
| `cldr/49/common/main/my.xml` | 431002 | `ad1508b21c9a393afce81417cdd947fae54b1a33f52613d592a73489bdcda881` |
| `cldr/49/common/main/nb.xml` | 434 | `acd29035a2b6dce30ad9cee6fd777626453ffa80c1759fee9b0760e6099039de` |
| `cldr/49/common/main/ne.xml` | 496479 | `f61ea56ce8a6a8fd85fa906784e9c3d6cce5270cac409448834bba9a9576499c` |
| `cldr/49/common/main/nl.xml` | 897551 | `d423c9f9a880650153fc548bc8cbbc575c3478dd16b208d467ee30d0d0d52332` |
| `cldr/49/common/main/nn.xml` | 490146 | `30cac90c46840c8c8d98375b4d301fc871e4e4181f53206225ad8b8ee3f63dfd` |
| `cldr/49/common/main/no.xml` | 818840 | `f86fb14e337eca3cc3b58c96a3681649d54481ee9d5808cbdc9256dd52569bb6` |
| `cldr/49/common/main/or.xml` | 498738 | `e632657d86e8a2086fe958c3e1b644e7d265f49f73d56050a648c094e3cf3b59` |
| `cldr/49/common/main/pa.xml` | 540474 | `961c09a9c782caa5335a5130389b281a203cd6e112d77ed8424624e65cf14ef0` |
| `cldr/49/common/main/pcm.xml` | 422239 | `f49491b414af4d79b1dd48e0975deb56d2e0a6fc0ca457f14cafe1f60862ae27` |
| `cldr/49/common/main/pl.xml` | 790927 | `544d6f4bca919d0442ec9cfb285f1bdbe45e151941d18f057088b38feaad78d1` |
| `cldr/49/common/main/ps.xml` | 448329 | `87af88cb12103e5254806398207c730862f138561e9e96354fe5d57be942ad9e` |
| `cldr/49/common/main/pt.xml` | 513887 | `f5511280d86e4382116882525ae0c88c906dd6fe0cbc892122f768f2fafd46ec` |
| `cldr/49/common/main/qu.xml` | 356661 | `5476c58ce2a7e9f0680c9c077d4c92a1eb005f418099a63e792dd7bf9f2b23de` |
| `cldr/49/common/main/ro.xml` | 607697 | `cefaee91749db3a7a9b622fbbd664f0cbcb2eaea9312592ba824b65c65784603` |
| `cldr/49/common/main/root.xml` | 267305 | `7447cc014ec93a1425a2ab51e3d2b5cc48e6865c95350caa0fca36cbebcc93e6` |
| `cldr/49/common/main/ru.xml` | 975269 | `560c49327a1ccf53fe680be779718b7a67cc304ca0044c9d8a7a571d90e05502` |
| `cldr/49/common/main/sd.xml` | 443692 | `b123f77fcd43ee94789acdd00118cedebd5a208221f7668ac75e53669add3e5c` |
| `cldr/49/common/main/si.xml` | 486677 | `979f04dd9a538675a42f5c60135e8070813595c7697d6467ea6cf55cdd558ee4` |
| `cldr/49/common/main/sk.xml` | 831003 | `613dbcedbe44369ba7d6d3786a00ec3bea7a0c285f92dd32a19868e6c0c775c1` |
| `cldr/49/common/main/sl.xml` | 773737 | `122456097cae51a14110c5aef51f91f4efd725849a9ddaaba6e443ff45e54174` |
| `cldr/49/common/main/so.xml` | 672525 | `4c638cc42aaeae6271af979ef18f99427d6a2cf374b3c92f456514ce33ba087e` |
| `cldr/49/common/main/sq.xml` | 430811 | `0fad011ca8516c2cb767be636e875ea6b5b4faa0c18578c52b42b248e405f05f` |
| `cldr/49/common/main/sr.xml` | 670277 | `cbc48ecf76de4c3b19f562927487e3aed5b32673fb868588f37c6cbf6bd9b532` |
| `cldr/49/common/main/sr_Latn.xml` | 612549 | `02b8dc67dcdd279efb8b545201de01a7b1e0419d949280918853b7b4b4296e95` |
| `cldr/49/common/main/sv.xml` | 559373 | `e5eff098ff812aa897b67394132ae1319b923dc3cab5bb41f2d6f44552ba35d0` |
| `cldr/49/common/main/sw.xml` | 436904 | `3ed8ee3a74ee1550bf2aff085f286fff146ee88ff53f6c98a4b766cc0406968c` |
| `cldr/49/common/main/ta.xml` | 631926 | `69ca3f6a2792ed1ce1cc01a708462ae30d5fc25e25e026b73c1fa3b1fb63c626` |
| `cldr/49/common/main/te.xml` | 559016 | `1aa12145900c5cd6f874b64febf2b42c65f13a3bbbb4867263d79a585fec7f9f` |
| `cldr/49/common/main/th.xml` | 556167 | `49a0b84341deb39d47bdf0973e50d2f9a042191e0887d11e7dc2637d3c065fb0` |
| `cldr/49/common/main/tk.xml` | 420947 | `b3bf4a89c26c6d6bde83ad1a747c4e508affcd0a5ca6c682da4f1820e7f4508f` |
| `cldr/49/common/main/tr.xml` | 492155 | `5193729c7cc9e12034f8ad405ca1a58f5c558f44f1e9ce8c7246b65dfda30ad4` |
| `cldr/49/common/main/uk.xml` | 864239 | `2505f6305981b3b899f5d328e083f119adeb2fa06ba62462222ee96aab81f23b` |
| `cldr/49/common/main/ur.xml` | 469286 | `116681c6d2a6b163cc2e7c7b89d5e1f084b0c4eaa02890fdb6369f3e4f0ca2a2` |
| `cldr/49/common/main/uz.xml` | 418398 | `a18b03a58fb44a007f452b508462881264512fe026b12fe38a7800556974adc7` |
| `cldr/49/common/main/vi.xml` | 512696 | `ef90f48b85b056cd3b8867a393b3aa37f29d8ce258431b7bd224ab2ae2ab68a3` |
| `cldr/49/common/main/yo.xml` | 364620 | `cc9e3e5f991dc7a58665339a189c685855f055884fea6021ac0b8c295f834fbe` |
| `cldr/49/common/main/yue.xml` | 494996 | `32a1ca184865b4c7f9f94e7ad948312bcf56d8c22c884d54bb0b98be2debaa40` |
| `cldr/49/common/main/yue_Hans.xml` | 493676 | `b560f654a8346ff08c4a81f27daab22eff75ad732b33d615453e5ca8a82cf0c9` |
| `cldr/49/common/main/zh.xml` | 601704 | `95a7bf986c594389498b7c9243e255d3c466ab27df7efed8be11e9a1fccfa6ec` |
| `cldr/49/common/main/zh_Hant.xml` | 756203 | `3be346c61c1960ceeb03cd199749fcaa93eaf0338469a76ed2cdec6b1728242c` |
| `cldr/49/common/main/zu.xml` | 446459 | `d422c64d979e5c784fef6f81e8fb42584dbc6b2a7ca7e8c8137fa28a2ebdf25b` |
| `cldr/49/common/properties/coverageLevels.txt` | 4743 | `73c6f3e924d948c3191742c17c1ead2341ae51ba83976fb68c3fb1b605033bb8` |
| `cldr/49/common/supplemental/supplementalData.xml` | 394860 | `745150ec1408d50e1a272b65654a5dd645f3e60f5cc2898b576f725b28538d1a` |
| `cldr/49/common/supplemental/likelySubtags.xml` | 928588 | `114019e183cffd98262c8c137d40d215124f80d9ba474a594d6ffa1b551b0a96` |
| `cldr/49/common/supplemental/supplementalMetadata.xml` | 179885 | `b06614fc2c9aab3b9a9f7e8bf9328f4f7a95d89b2d2dbb300d0caff0f885c164` |
| `cldr/49/common/validity/region.xml` | 1905 | `e751e0eedd46b52c38f3cdb72b0fab61ac8b48e052e8b28ba74b6ac26c4c8cb1` |
| `cldr/49/common/uca/CollationTest_CLDR_NON_IGNORABLE.txt` | 18782901 | `950b89cb252015170530fde6a3f4fcc1a61f8f650ed5664ac41e3a514481616e` |
| `cldr/49/common/uca/CollationTest_CLDR_SHIFTED.txt` | 20125897 | `e0d088ef65ed9eaefb4b49250a59d8b205ee495369469915c1797021634d65d7` |
| `cldr/49/common/uca/README.md` | 366 | `4b9c9539a5b51d3be639542ece3a434dd5cbbd78287a512f525340100be033ed` |
| `cldr/49/common/uca/allkeys_CLDR.txt` | 2349368 | `cd5bc1048dfb692f0be1944f368905ea9651356dabb9e082cee713ee820cd39d` |

## IANA time zone database 2026f

Released 2026-10-27 (the first entry of the release's `NEWS`). Source: `tzdata2026f.tar.gz` from https://data.iana.org/time-zones/releases/ (SHA-256 `01b4a91cec5167ed48c11e8ab78f2048cead78ce94b0cafcad0ae8c5a3044d3d`), the latest release on 2026-12-09. Fetched 2026-12-09 for DB 23 (JAM-750); the user approved the download and pinning the release here.

Pinned: the `TDATA` files that the release's `Makefile` compiles by default (`africa`, `antarctica`, `asia`, `australasia`, `europe`, `northamerica`, `southamerica`, `etcetera`, `factory` and `backward`; `DATAFORM=main`, no `backzone`), plus `version`, `LICENSE`, `zone.tab`, `zone1970.tab` and `iso3166.tab`. Every file is under 1 MB, so none is in Git LFS. `crossdb-tzgen` compiles them into `crossdb-types` (DB 23).

To upgrade, add a sibling release directory (for example `tz/2027a/`) and regenerate; the release compiled in is reported by `crossdb_types::tz::release()`.

| File | Bytes | SHA-256 |
| -- | --: | -- |
| `tz/2026f/LICENSE` | 252 | `0613408568889f5739e5ae252b722a2659c02002839ad970a63dc5e9174b27cf` |
| `tz/2026f/africa` | 58273 | `f2851d4be4a4925cbdc9d56e10d780bccadb89d6ffb9aed78c3e35f97c200aed` |
| `tz/2026f/antarctica` | 14080 | `e410ad71c9450828c592d21419301d41ac79ce50159fd0ac2d6c5031cb6bdfe6` |
| `tz/2026f/asia` | 193525 | `02b69728085f6b0c999da70de2f1f9a2d8952b533a450d53bb41e03eb7d0e92e` |
| `tz/2026f/australasia` | 98595 | `846ba455578e3e0f9eb850f05be3cc06d02ff51bbe4b726f755be9dc765f16c9` |
| `tz/2026f/backward` | 14051 | `b8296b9ef1ece72d813878132c0f17e2c52b26af6004eeb9c37d049b64cd9401` |
| `tz/2026f/etcetera` | 3124 | `7281f095b42c13c4ae36b8bcba884e81dbb38127221fc1d9805c4dbf852487db` |
| `tz/2026f/europe` | 188472 | `fec11bf6c6bd0619a8777bbdaa2ecd184fde291cb4b97efa87d334c7145ba3c2` |
| `tz/2026f/factory` | 989 | `ae2ec1d36dabf79a69cb7dd4fb6fd9168d05fc8cfd31aee2dd19e4f18beb9885` |
| `tz/2026f/iso3166.tab` | 4841 | `837c80785080c8433fd9d4ea87e78f161ac7a40389301c5153d4f90198baeb2a` |
| `tz/2026f/northamerica` | 185726 | `da7366f6e0862ed15cb787dd056dca3a255df2ec50d19ff0a9f54eeb1562083a` |
| `tz/2026f/southamerica` | 96359 | `df4f2ae71a6980a76038f51bfc4cdaaca9af5ba8799df0b5bc73283db68c8cd6` |
| `tz/2026f/version` | 6 | `9f9a9e6bfd18cd6a0a4d65764931072577edcbb731981a068ef52bba6615b1de` |
| `tz/2026f/zone.tab` | 18809 | `e2e8e31c4e10f44576c79345e76060591dbb3eef6ce14e006afc8a373caa9593` |
| `tz/2026f/zone1970.tab` | 17592 | `5f23781702bf51408ff1581daa109ab3b9257fb433b1554e579d92172892c0cf` |

## ICU 79.1 collation test data

Released 2026-10-22 (GitHub release `release-79.1` of https://github.com/unicode-org/icu, the latest release on 2026-12-10). Source: `icu4c/source/test/testdata/collationtest.txt` and the repository's `LICENSE` at tag `release-79.1`, from https://raw.githubusercontent.com/unicode-org/icu/release-79.1/. Fetched 2026-12-10 for DB 24 (JAM-751); the user approved pinning this file as test-only data the same day. Licence: Unicode License v3 (`icu/79.1/LICENSE`). Under 1 MB, so not in Git LFS. `crossdb-unicode`'s `collation_icu` test runs its root and locale sections.

| File | Bytes | SHA-256 |
| -- | --: | -- |
| `icu/79.1/LICENSE` | 27718 | `e09827667e0bb3c808b2a463548ba814a5e6249b67353234d70c8dfc2bcc417d` |
| `icu/79.1/collationtest.txt` | 45308 | `5bb56ba843a54ed559008cc9254009bc0b61261ee183edc1af994626794458d6` |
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

## libc-test: math vectors

The double-precision test vectors of the 11 functions of `crossdb-prims`' libm (`sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`, `exp`, `log`, `log10`, `pow`) from libc-test's `src/math/sanity/`, `src/math/special/` and `src/math/ucb/`, with its `COPYRIGHT` and `src/math/ucb/README`, from https://repo.or.cz/libc-test.git at commit `63e36e934e8f2bedf645303a90b64098e2af6c8f`. Each line is `T(<rounding mode>, <input(s)>, <expected result>, <error of the expected result in ulps>, <exceptions>)`; `crossdb-prims`' `tests/libm_vectors.rs` reads the round-to-nearest (`RN`) lines. The `ucb/` vectors come from Sun's ucbtest (http://www.netlib.org/fp/ucbtest.tgz), reformatted by libc-test, which rounded some expected results correctly to follow C99 Annex F (`ucb/README`). Added by DB 18 (JAM-745, decisions 108 and 109, user-approved 2026-12-12). Fetched 2026-12-12.

| File | Bytes | SHA-256 |
| -- | --: | -- |
| `libc-test/63e36e9/COPYRIGHT` | 1314 | `41b8f2e2706012eb534f89e72ff547308cb81dcb9acf077c40a9058a7c06088d` |
| `libc-test/63e36e9/sanity/acos.h` | 820 | `416f9a06530005a3c121c99dd78d702a7b59244e937e64c778c1db06ecd71ee7` |
| `libc-test/63e36e9/sanity/asin.h` | 820 | `9aef55c3c94b30982100aed74d6503efffa920fc9086af6b64780fc0ed5b9340` |
| `libc-test/63e36e9/sanity/atan.h` | 820 | `7f5625b004023f82331fe5703d7b9f32f795c673417b580dc2a41f9976a16a64` |
| `libc-test/63e36e9/sanity/atan2.h` | 1070 | `2d01a296661927227c3861beedfeeaef5293b4059d0d33df5ee1b2dcc2104c29` |
| `libc-test/63e36e9/sanity/cos.h` | 820 | `d794bd566b69f579d1a1f766eb784a657dbb43df84fdcd6016337628494507e8` |
| `libc-test/63e36e9/sanity/exp.h` | 820 | `832e94db157f51fa3b98888c6433bf6c1a00e8d9b5fce443a514334ab21d69ac` |
| `libc-test/63e36e9/sanity/log.h` | 820 | `ddf01c4b49c4e92a5fc309c07a1fd2998f9a68d03d5281220f9347b770ac63f0` |
| `libc-test/63e36e9/sanity/log10.h` | 820 | `2d5b3bc72684bc2edd1c4d171961cea06243072fb782b262267245e4f2dff942` |
| `libc-test/63e36e9/sanity/pow.h` | 1070 | `5e05d64d8d5f462c5c25f5cd68ad14240854133cd38e02e64cbb28efc9ab1920` |
| `libc-test/63e36e9/sanity/sin.h` | 820 | `41a3b07a54b9980079d47e6f06232d6b7509d8f522cf949b580034b986a537aa` |
| `libc-test/63e36e9/sanity/tan.h` | 820 | `5ea1b923721443ea8ebdf51eb014b492807affecc5e5349dee06159a595bfdce` |
| `libc-test/63e36e9/special/acos.h` | 808 | `ec7d54ca757d3d2dc015d054b6c51c4e436025e0a372e5dfaf3f2c63dcd71417` |
| `libc-test/63e36e9/special/asin.h` | 802 | `f38b0ceaf9588a98bf52d19647bac7985f7f49f32ff42b5239fa689e512faf31` |
| `libc-test/63e36e9/special/atan.h` | 638 | `db60d027f78e5574908b84ef98e0551957a96658433130b70f59df4a1304bd14` |
| `libc-test/63e36e9/special/atan2.h` | 3192 | `1e84823ffe826c0a842bb59617dd0bce97ca1af59b5503dbf68f26e00c98cb56` |
| `libc-test/63e36e9/special/cos.h` | 6378 | `0c4c2444193b0d74abf44455ec2d58012dc6d9cb1315dcf55b95b63d834ea42f` |
| `libc-test/63e36e9/special/exp.h` | 872 | `ade9678355d08a7c4be5be4817d23ad52d5d5ac2af31c39e110c61b121be805e` |
| `libc-test/63e36e9/special/log.h` | 642 | `5b097fe840a67ecf3b91caef05078ecb26c0ef5589771c9cbba5c497c1fb0c83` |
| `libc-test/63e36e9/special/log10.h` | 642 | `5b097fe840a67ecf3b91caef05078ecb26c0ef5589771c9cbba5c497c1fb0c83` |
| `libc-test/63e36e9/special/pow.h` | 9739 | `87250c1a2edf0aff30edf8e798ec66bdbf80508ddadbc8d72ac521c4647c686b` |
| `libc-test/63e36e9/special/sin.h` | 392 | `5a9bfa9095e56abe4deff4f6b20f1d15763e1cc212ee887d4b15324eef0bf70d` |
| `libc-test/63e36e9/special/tan.h` | 392 | `5a9bfa9095e56abe4deff4f6b20f1d15763e1cc212ee887d4b15324eef0bf70d` |
| `libc-test/63e36e9/ucb/README` | 207 | `1073e41e3c21fb67c3537474c1f14084182e6b442e2d9c1c7c42dc575cd1cef0` |
| `libc-test/63e36e9/ucb/acos.h` | 14160 | `8ab81af8e8bc29aeb304ec93724341137e080439e53be3db18fde85878adfd23` |
| `libc-test/63e36e9/ucb/asin.h` | 18909 | `30ee846bafc8416f3ba23864d693b1563d10426b0abfaa8da3a8a1bc4637b85a` |
| `libc-test/63e36e9/ucb/atan.h` | 15527 | `c90427e984ca8219b251729ac9c421e091834017cda4ac186d64e0d685de9d41` |
| `libc-test/63e36e9/ucb/atan2.h` | 20733 | `28b5162bd7cb93ed5c90afffca0f7f37a8dcdea3710e7973950c45911bb7496e` |
| `libc-test/63e36e9/ucb/cos.h` | 14217 | `196b6b815a3e3eaaea837d1a18acbdbbf997b06ffdbbe0a955a1ee3ddba01a19` |
| `libc-test/63e36e9/ucb/exp.h` | 27634 | `40cefb0c803f0966df914046421d4368be67ad1fc1d76dc8f2dc48e294674028` |
| `libc-test/63e36e9/ucb/log.h` | 23781 | `726f9acd8a24793de37af264db6ae1faff2d0666f412ce4c8983c2dba892b181` |
| `libc-test/63e36e9/ucb/log10.h` | 20927 | `d8ae26d145279bebe76255e3b17a30b740cf2e9ce09c145b50017554737589f8` |
| `libc-test/63e36e9/ucb/pow.h` | 163594 | `9fc49fb91af37ce0409b4e00bf9148218c905bc68f75cff8ff0aa62dd0fb130f` |
| `libc-test/63e36e9/ucb/sin.h` | 14101 | `1e2e547f4f167496b5184fb1ce0bcb6c9ecf8ff1a94c221ca020c7208d4393c2` |
| `libc-test/63e36e9/ucb/tan.h` | 15266 | `6ad4745c0608e2c1aadde4e75d89c7f3d273c975f1bcfe896ffa22b6d778d643` |

## JSON Schema 2020-12 meta-schemas (shipped)

The 2020-12 dialect's meta-schema and its eight vocabulary meta-schemas, as published at `https://json-schema.org/draft/2020-12/schema` and `https://json-schema.org/draft/2020-12/meta/<name>`, each saved under the path its URL names. They are byte for byte the same as the files on the `2020-12` branch of https://github.com/json-schema-org/json-schema-spec (checked 2026-12-14). Fetched 2026-12-14 by DB 18 (JAM-745, decisions 211 and 224). `crossdb-exec` embeds them (`crates/crossdb-exec/src/jsonschema/`), so a schema can name or `$ref` them without any network access. Unlike the other files here, these ship in CrossDB's binaries.

Licence: that branch's README says its material "is licensed under the AFL or BSD license", and the repository's `LICENSE` (`json-schema/2020-12/LICENSE`, from the `main` branch, fetched 2026-12-14; the `2020-12` branch has no licence file) gives the BSD 3-clause licence or the Academic Free License 3.0. CrossDB uses them under BSD 3-clause (user-approved 2026-12-14, decision 224), which asks binary distributions to reproduce the copyright notice and licence: `crossdb/NOTICE` carries them.

| File | Bytes | SHA-256 |
| -- | --: | -- |
| `json-schema/2020-12/LICENSE` | 11739 | `909b25a80d4945b21d3adb2fb17f90bf592e0274bdf117c069c088a8e44dc7b6` |
| `json-schema/2020-12/meta/applicator.json` | 1560 | `bf273b26f9f735b93ece78f2b61b36676e1d122ce78ab37ad5a2e45dfa1ca2b1` |
| `json-schema/2020-12/meta/content.json` | 423 | `a10456605b2b5bb12a1b4dcfc0300f02f54d3e8bb3646bed7724583866627682` |
| `json-schema/2020-12/meta/core.json` | 1471 | `21f79d143fab1f180245c331e5657057045b36794d41fe151e6e4fed65035299` |
| `json-schema/2020-12/meta/format-annotation.json` | 342 | `5c79404f831dd905c0f40fefac7c6f3e51bf3729b4a876a5c2020178d97f3bcc` |
| `json-schema/2020-12/meta/format-assertion.json` | 340 | `6a5a8e13c605e3eff51f9bf8da18078880d81ff1634e391760ccc2e16ee2146f` |
| `json-schema/2020-12/meta/meta-data.json` | 794 | `c664d438a84d58889c8edecd248ce2f945a4bc0e3b087323b11303dc136abfbe` |
| `json-schema/2020-12/meta/unevaluated.json` | 406 | `fc99f32188da41689a9382af174dd42e8b255e4374965c157b8286556b4ab2bc` |
| `json-schema/2020-12/meta/validation.json` | 2735 | `e921c5b79264d3689af01c1af1ffdf692e09f1c45df90a0f08eb7288c9acdeab` |
| `json-schema/2020-12/schema.json` | 2452 | `41da76f5afb7ce062d248f762463a92f7ca47e4e0f905b224ba6afeef91ded0f` |

## JSON-Schema-Test-Suite: validation tests

The `validation/tests` directory (with that directory's `README.md`) of https://github.com/json-schema-org/JSON-Schema-Test-Suite at commit `c03f61e290a7f2d36f31ec16d2570c391c594797` (2026-12-09), with the repository's `LICENSE`. Each file holds test cases: a schema, optional `externalSchemas` keyed by retrieval URI, an optional `compatibility` range of dialects, and tests (an instance and whether it is valid). `crossdb-exec`'s JSON Schema tests run the cases compatible with Draft 2020-12. Test-only data, added by DB 18 (JAM-745, decision 52, user-approved). Fetched 2026-12-13. Every file is in Git LFS; `json-schema-test-suite/c03f61e/SHA256SUMS` lists each file's SHA-256 (89 files), and the tests check them.

## test262: RegExp tests

The `test/built-ins/RegExp` directory of https://github.com/tc39/test262 at commit `e4a5a93b463b02653ce963c58c9fabbfaec528d3` (2026-12-12), with the repository's `LICENSE`. Each file is a JavaScript test with a YAML front matter (`features`, `flags`, `negative`, `includes`). `crossdb-exec`'s ECMA-262 regex tests read the cases they can run without a JavaScript engine and list the rest as not run. The generated property-escape tests are for Unicode 17.0.0 (their front matter says so). Test-only data, added by DB 18 (JAM-745, decision 215, user-approved 2026-12-13). Fetched 2026-12-13. Every file is in Git LFS; `test262/e4a5a93/SHA256SUMS` lists each file's SHA-256 (1,884 files), and the tests check them.
