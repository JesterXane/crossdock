# JAM-951 transport spike: results

- Machine: Intel(R) Core(TM) Ultra 9 185H, 22 logical processors, Microsoft Windows 10.0.26300
- Runtime: .NET 10.0.15, X64
- Engine CPU 10, separate-core caller CPU 12, sibling caller CPU 11
- Runs 30 x 1,000,000 entries (warm-up 50,000), seed 951, payloads 0-64 bytes, spin cap 50000 ns
- Stamp: CPU counter, 3.072 ticks/ns (calibrated against Stopwatch), invariant: True; one stamp costs 6.5 ns (Stopwatch: below its resolution, resolution 100 ns)
- Hardware limit (cache-line ping-pong, round trip = 2 x one-way): separate cores 71.0 ns, sibling threads 40.0 ns
- Latency is per entry, from just before submit to the reap that delivered its last statement; each figure is the median across runs, with a percentile-bootstrap 99% interval (10,000 resamples).

## 1 in flight, 1 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 592 | 817 [701, 929] | 2564 | 1,491,116 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 2494 | 13378 [11436, 15154] | 63638 | 185,613 | -1538.0% |
| SQ/CQ rings, event wait | candidate 1 | 431 | 727 [689, 777] | 1987 | 1,992,241 | +11.0% |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 300 | 400 [380, 427] | 604 | 2,815,360 | +51.1%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 498 | 811 [726, 859] | 1997 | 1,839,222 | +0.8% |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 167 | 263 [257, 281] | 403 | 4,920,900 | +67.8%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 365 | 507 [489, 576] | 1409 | 2,172,643 | +37.9%, meets rule 18 |
| Queue exports, spin-then-park | extra | 334 | 476 [456, 518] | 775 | 2,736,741 | +41.8%, meets rule 18 |
| In-place completion, spin-then-park | extra | 281 | 372 [358, 409] | 585 | 2,942,119 | +54.5%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 168 | 269 [266, 289] | 446 | 5,156,069 | +67.1%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 255 | 317 [298, 365] | 498 | 3,667,792 | +61.2%, meets rule 18 |
| System.Threading.Channels (managed engine) | rival | 1752 | 2308 [2170, 2635] | 8130 | 565,055 | -182.6% |
| Disruptor-net, busy spin (managed engine) | rival | 358 | 537 [503, 555] | 689 | 2,373,641 | +34.3%, meets rule 18 |
| Disruptor-net, yielding (managed engine) | rival | 350 | 637 [547, 702] | 832 | 2,349,482 | +22.0% |
| IOCP post and dequeue, one thread | rival | 424 | 2023 [1750, 2145] | 2562 | 2,051,584 | -147.7% |
| IOCP hand-off to a waiting engine thread | rival | 8618 | 16637 [13246, 20564] | 267939 | 98,196 | -1937.0% |

## 64 in flight, 1 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 4927 | 10258 [9830, 11135] | 29448 | 6,571,136 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 4989 | 10640 [9916, 11923] | 36464 | 6,548,080 | -3.7% |
| SQ/CQ rings, event wait | candidate 1 | 3145 | 6482 [6310, 6763] | 17007 | 10,234,124 | +36.8%, meets rule 18 |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 3063 | 6081 [5968, 6372] | 10831 | 10,712,143 | +40.7%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 3584 | 7613 [7439, 8151] | 24820 | 9,592,369 | +25.8%, meets rule 18 |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 1247 | 2721 [2684, 2984] | 5394 | 24,239,964 | +73.5%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 4814 | 9495 [9206, 9768] | 26061 | 7,036,514 | +7.4% |
| Queue exports, spin-then-park | extra | 4565 | 9401 [8828, 9710] | 24044 | 7,152,878 | +8.3% |
| In-place completion, spin-then-park | extra | 3567 | 6922 [6516, 7916] | 12948 | 10,041,347 | +32.5%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 1542 | 3321 [3208, 3515] | 5815 | 20,669,065 | +67.6%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 2873 | 6000 [5606, 6333] | 10865 | 10,831,897 | +41.5%, meets rule 18 |
| System.Threading.Channels (managed engine) | rival | 12857 | 28771 [24474, 42088] | 82652 | 3,456,041 | -180.5% |
| Disruptor-net, busy spin (managed engine) | rival | 2413 | 4931 [4725, 5192] | 7931 | 14,769,650 | +51.9%, meets rule 18 |
| Disruptor-net, yielding (managed engine) | rival | 2393 | 4859 [4663, 5151] | 7977 | 14,933,772 | +52.6%, meets rule 18 |

## 1 in flight, 8 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 1056 | 1428 [1328, 1645] | 6190 | 6,878,073 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 3346 | 12648 [11699, 16111] | 59100 | 1,306,580 | -785.4% |
| SQ/CQ rings, event wait | candidate 1 | 681 | 910 [835, 1029] | 3203 | 10,644,558 | +36.3%, meets rule 18 |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 504 | 697 [651, 782] | 2199 | 13,404,184 | +51.2%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 730 | 949 [928, 1128] | 4036 | 9,807,894 | +33.6%, meets rule 18 |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 321 | 424 [396, 451] | 806 | 22,149,905 | +70.3%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 1078 | 1629 [1553, 1850] | 9632 | 6,616,041 | -14.0% |
| Queue exports, spin-then-park | extra | 846 | 1315 [1240, 1426] | 3219 | 8,916,407 | +8.0% |
| In-place completion, spin-then-park | extra | 482 | 697 [645, 785] | 2350 | 13,078,583 | +51.2%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 330 | 471 [452, 486] | 925 | 20,974,428 | +67.0%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 532 | 736 [673, 783] | 2401 | 13,602,122 | +48.5%, meets rule 18 |
| System.Threading.Channels (managed engine) | rival | 2000 | 3684 [3437, 3859] | 8920 | 3,769,309 | -157.9% |
| Disruptor-net, busy spin (managed engine) | rival | 876 | 1139 [1108, 1159] | 2887 | 8,567,201 | +20.3%, meets rule 18 |
| Disruptor-net, yielding (managed engine) | rival | 855 | 1113 [1084, 1193] | 3028 | 8,650,415 | +22.1%, meets rule 18 |

## 1 in flight, 64 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 9910 | 17871 [15660, 22181] | 92690 | 6,497,712 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 9786 | 18936 [17625, 25285] | 140225 | 5,663,932 | -6.0% |
| SQ/CQ rings, event wait | candidate 1 | 2349 | 12104 [10710, 13720] | 26031 | 17,267,490 | +32.3%, meets rule 18 |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 2120 | 3209 [2870, 3503] | 8060 | 26,733,232 | +82.0%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 2508 | 12208 [11673, 13059] | 31650 | 16,401,233 | +31.7%, meets rule 18 |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 1570 | 2200 [2112, 2337] | 5886 | 35,253,949 | +87.7%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 8840 | 14052 [12731, 15654] | 42204 | 6,657,382 | +21.4%, meets rule 18 |
| Queue exports, spin-then-park | extra | 6196 | 9041 [8578, 9561] | 28794 | 9,867,822 | +49.4%, meets rule 18 |
| In-place completion, spin-then-park | extra | 2192 | 3232 [2959, 3574] | 8263 | 26,209,995 | +81.9%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 1662 | 2327 [2209, 2464] | 6351 | 33,332,625 | +87.0%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 3714 | 15501 [14648, 17919] | 59798 | 7,714,847 | +13.3% |
| System.Threading.Channels (managed engine) | rival | 16249 | 34560 [31309, 46355] | 104585 | 3,499,825 | -93.4% |
| Disruptor-net, busy spin (managed engine) | rival | 5187 | 6340 [6082, 7022] | 14700 | 12,180,082 | +64.5%, meets rule 18 |
| Disruptor-net, yielding (managed engine) | rival | 4999 | 6274 [5891, 6882] | 14332 | 12,300,372 | +64.9%, meets rule 18 |

## 64 in flight, 8 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 17196 | 36739 [33520, 49256] | 148383 | 16,783,452 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 20344 | 32733 [28842, 39440] | 107795 | 20,399,793 | +10.9% |
| SQ/CQ rings, event wait | candidate 1 | 7009 | 10478 [9730, 12690] | 33986 | 55,846,615 | +71.5%, meets rule 18 |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 6827 | 10105 [9615, 11882] | 31226 | 57,150,983 | +72.5%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 12851 | 30477 [21401, 54215] | 161791 | 26,412,546 | +17.0% |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 5180 | 10340 [9748, 11454] | 16488 | 52,461,208 | +71.9%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 18641 | 27257 [26280, 29527] | 59214 | 22,591,838 | +25.8%, meets rule 18 |
| Queue exports, spin-then-park | extra | 15042 | 33567 [31670, 36496] | 54289 | 17,672,428 | +8.6% |
| In-place completion, spin-then-park | extra | 7996 | 14021 [12953, 17032] | 36504 | 39,289,871 | +61.8%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 5772 | 12241 [11710, 13033] | 26206 | 45,800,760 | +66.7%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 11585 | 25280 [24276, 26254] | 54269 | 25,630,452 | +31.2%, meets rule 18 |
| System.Threading.Channels (managed engine) | rival | 109861 | 176295 [148218, 206308] | 361006 | 3,979,074 | -379.9% |
| Disruptor-net, busy spin (managed engine) | rival | 20870 | 44235 [43093, 46655] | 55817 | 12,537,373 | -20.4% |
| Disruptor-net, yielding (managed engine) | rival | 19865 | 41967 [41371, 44314] | 64670 | 13,141,778 | -14.2% |

## 64 in flight, 64 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 81376 | 193001 [154133, 281079] | 1085289 | 29,143,841 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 126938 | 203779 [181375, 287641] | 973162 | 27,481,299 | -5.6% |
| SQ/CQ rings, event wait | candidate 1 | 47028 | 88004 [76096, 122001] | 397262 | 64,233,189 | +54.4%, meets rule 18 |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 45867 | 69651 [62493, 77158] | 131603 | 68,094,166 | +63.9%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 58741 | 161795 [118784, 298542] | 1274445 | 42,499,349 | +16.2% |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 54144 | 83805 [76820, 98779] | 154231 | 55,296,747 | +56.6%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 125523 | 193303 [167127, 276347] | 561535 | 28,933,081 | -0.2% |
| Queue exports, spin-then-park | extra | 83298 | 146956 [127875, 173787] | 336290 | 36,294,027 | +23.9% |
| In-place completion, spin-then-park | extra | 50598 | 89397 [80475, 95016] | 216595 | 50,419,672 | +53.7%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 49145 | 83767 [79576, 90135] | 155669 | 48,605,783 | +56.6%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 94610 | 164048 [153844, 199601] | 408684 | 25,545,022 | +15.0% |
| System.Threading.Channels (managed engine) | rival | 906610 | 1210841 [1127912, 1389947] | 3081627 | 4,306,507 | -527.4% |
| Disruptor-net, busy spin (managed engine) | rival | 143698 | 349212 [343882, 372726] | 498403 | 13,269,466 | -80.9% |
| Disruptor-net, yielding (managed engine) | rival | 140200 | 346148 [334629, 363113] | 524590 | 13,986,401 | -79.4% |

