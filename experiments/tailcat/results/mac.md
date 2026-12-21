# Mac same-host results

Five trials per row. Medians except for the completion range. CPU and peak RSS show sender / receiver.
Setup and first byte are marker and payload observations for pipes. For PeerDrop they are sender path and first observed receiver staging write. See [method](../README.md).

## Transport pipes

| Mode | MiB | Setup ms | First ms | Verified ms | Range ms | MB/s | CPU ms | RSS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| tailcat | 1 | 16.21 | 16.25 | 31.23 | 31.1–42.5 | 33.57 | 53.0 / 66.7 | 29.3 / 31.4 |
| tailcat | 100 | 23.80 | 23.85 | 1859.27 | 1333.2–2708.5 | 56.40 | 2865.1 / 3042.4 | 41.4 / 43.9 |
| iroh | 1 | 12.78 | 12.82 | 22.56 | 22.2–24.2 | 46.47 | 25.8 / 33.8 | 14.3 / 13.6 |
| iroh | 100 | 20.00 | 20.06 | 1330.83 | 751.7–1754.6 | 78.79 | 982.1 / 887.6 | 17.3 / 15.5 |

## Full transfer

| Mode | MiB | Setup ms | First ms | Verified ms | Range ms | MB/s | CPU ms | RSS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| peerdrop | 1 | 10.00 | 41.65 | 66.00 | 65.7–68.5 | 15.89 | 34.3 / 64.7 | 20.3 / 20.2 |
| peerdrop | 100 | 15.00 | 89.03 | 2323.47 | 1906.3–2845.2 | 45.13 | 1867.3 / 2004.2 | 24.6 / 20.8 |
