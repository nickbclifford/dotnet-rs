# Canonical lookup slice: matched verification

Predecessor `f3d2a56b`; Plan 28b `44b2efcb73b7fea7e2a4a36214f0b5bde0306e3b`. ST and MT `bench-fat`, CPU 8, four Rayon threads, isolated Criterion homes, alternating order, 30 samples, 3 s warmup and 15 s measurement target. Exact prewarm and five fixed-work assertions per capture passed. The six fixture sources and generated method/IL fingerprints matched. Binary hashes, commands, fingerprints and raw output are in `/tmp/canonical-perf/` and `/tmp/construction-perf/bin/plan28/`.

| Lane | Workload | Predecessor mean [95% CI] ms | Candidate | Plan 28b | Instructions (predecessor / candidate / Plan 28b) |
|---|---|---:|---:|---:|---:|
| ST | reflection | 254.085 [252.873–255.361] | 269.181 [258.549–281.836] | 260.145 [258.328–262.362] | 12,952,254,773 / 12,949,192,671 / 12,998,950,536 |
| ST | string | 326.251 [325.579–327.083] | 325.224 [323.426–326.851] | 372.162 [369.794–374.567] | 19,118,474,870 / 19,117,700,967 / 19,258,727,366 |
| ST | gc | 250.783 [249.265–252.469] | 249.678 [248.615–250.884] | 260.029 [257.647–262.983] | 13,028,250,083 / 13,028,555,134 / 13,106,172,130 |
| ST | gc_cross_arena | 86.265 [86.113–86.431] | 86.855 [86.703–87.014] | 92.086 [91.856–92.337] | 11,270,867,149 / 11,270,913,439 / 11,306,284,068 |
| ST | dispatch | 356.915 [355.273–358.848] | 353.819 [352.937–354.813] | 391.662 [390.371–393.454] | 14,821,863,859 / 14,821,603,061 / 15,033,681,226 |
| ST | stack | 460.513 [457.729–465.360] | 462.747 [461.030–464.780] | 521.335 [517.819–525.195] | 17,687,307,957 / 17,662,989,030 / 18,027,801,438 |
| MT | reflection | 295.669 [294.036–297.431] | 296.510 [294.548–298.795] | 299.598 [298.390–300.741] | 13,330,519,788 / 13,337,296,437 / 13,372,071,378 |
| MT | string | 364.556 [363.332–365.593] | 368.246 [365.418–372.998] | 367.705 [364.417–371.372] | 19,214,277,647 / 19,214,794,192 / 19,337,822,561 |
| MT | gc | 277.839 [274.168–283.403] | 277.080 [276.297–277.856] | 287.071 [285.016–289.369] | 13,153,830,591 / 13,155,338,876 / 13,233,094,960 |
| MT | gc_cross_arena | 97.558 [96.959–98.238] | 96.947 [96.572–97.493] | 102.007 [101.705–102.339] | 11,333,183,954 / 11,335,912,668 / 11,370,422,133 |
| MT | dispatch | 506.730 [493.392–520.267] | 462.915 [447.998–477.364] | 530.806 [526.918–534.856] | 15,038,850,572 / 15,041,478,858 / 15,257,549,020 |
| MT | stack | 637.147 [617.975–653.847] | 652.402 [650.004–654.747] | 646.064 [638.599–652.196] | 17,768,514,891 / 17,785,960,363 / 18,146,024,706 |

The initial ST reflection time was 5.94% above the predecessor with essentially unchanged instructions. The reverse-order repeat did not reproduce it: 257.060 [253.280–261.831] / 255.540 [253.676–257.615] / 259.265 [257.866–260.949] ms (predecessor / candidate / Plan 28b).

`bash scripts/check_async_vm_workflows.sh canonical` exited zero in 412 seconds: 38 exact native, Tree Borrows Miri and CLI differential singleton runs. The full-framework reflection fixture is tested natively; the bare-loader array case drives the same retained array operation under Miri without requiring framework loading. The synchronized-entry retry remains until static synchronized type selection migrates.
