## Ubuntu 26.04

### Processor time of one answer

| File | nginx | Pitu | nginx, µs | Pitu, µs | Pitu in % of nginx | Pitu needs |
| --- | --- | --- | ---: | ---: | ---: | --- |
| `data.json` | none | none | 165 (144 to 252) | 158 (138 to 219) | 94.1 (80.0 to 107.2) | no clear difference |
| `data.json` | gzip | gzip | 420 (368 to 608) | 375 (308 to 508) | 86.1 (75.1 to 104.7) | no clear difference |
| `data.json` | gzip | zstd | 420 (368 to 608) | 215 (160 to 407) | 46.0 (38.1 to 110.8) | no clear difference |
| `page.html` | none | none | 399 (344 to 485) | 337 (286 to 467) | 84.4 (78.3 to 99.6) | less in every round |
| `page.html` | gzip | gzip | 2,667 (2,253 to 3,514) | 1,977 (1,797 to 2,658) | 74.2 (68.8 to 80.3) | less in every round |
| `page.html` | gzip | zstd | 2,667 (2,253 to 3,514) | 792 (662 to 1,123) | 29.4 (27.1 to 37.6) | less in every round |
| `app.css` | none | none | 1,047 (892 to 1,582) | 783 (716 to 1,207) | 75.5 (63.8 to 83.7) | less in every round |
| `app.css` | gzip | gzip | 7,210 (6,089 to 10,708) | 5,168 (4,852 to 7,595) | 76.0 (63.9 to 80.8) | less in every round |
| `app.css` | gzip | zstd | 7,210 (6,089 to 10,708) | 2,100 (1,870 to 3,052) | 29.4 (26.6 to 33.5) | less in every round |

### Size of an answer in bytes

| File | Original | nginx gzip | Pitu gzip | Pitu zstd |
| --- | ---: | ---: | ---: | ---: |
| `data.json` | 17,050 | 3,345 | 3,216 | 3,609 |
| `page.html` | 117,170 | 25,289 | 24,772 | 30,352 |
| `app.css` | 370,358 | 57,479 | 56,096 | 68,385 |

### Memory at the peak, 16 connections

| File | Coding | nginx, MiB | Pitu, MiB | Pitu needs |
| --- | --- | ---: | ---: | --- |
| `data.json` | none | 11.3 (11.2 to 11.4) | 7.9 (7.7 to 8.3) | less in every round |
| `data.json` | gzip | 11.6 (11.5 to 11.7) | 8.7 (8.6 to 9.1) | less in every round |
| `page.html` | none | 11.4 (11.4 to 11.5) | 8.5 (8.2 to 9.2) | less in every round |
| `page.html` | gzip | 11.7 (11.7 to 11.8) | 9.7 (9.4 to 12.7) | no clear difference |
| `app.css` | none | 13.3 (12.4 to 13.7) | 8.7 (8.3 to 9.2) | less in every round |
| `app.css` | gzip | 18.1 (17.3 to 18.8) | 14.1 (13.4 to 14.9) | less in every round |

### Memory in MiB, 256 connections that ask for `app.css` four times

| Server | Coding | Before | Peak | 15 s later | Answers without compression |
| --- | --- | ---: | ---: | ---: | ---: |
| nginx | none | 10.3 (2.0 to 10.4) | 21.7 (17.8 to 36.8) | 21.7 (17.8 to 22.9) | 0 (0 to 0) % |
| pitu | none | 6.3 (6.2 to 6.5) | 11.3 (11.1 to 11.4) | 9.2 (9.1 to 9.7) | 0 (0 to 0) % |
| nginx | gzip | 10.3 (6.9 to 10.4) | 121.7 (106.0 to 125.6) | 40.0 (28.9 to 44.8) | 0 (0 to 0) % |
| pitu | gzip | 6.4 (6.3 to 6.5) | 39.3 (38.2 to 40.0) | 9.7 (9.5 to 9.8) | 45 (39 to 51) % |
| pitu | zstd | 6.2 (6.1 to 6.4) | 33.7 (33.3 to 34.1) | 9.7 (9.6 to 9.8) | 6 (4 to 9) % |

## Ubuntu 24.04

### Processor time of one answer

| File | nginx | Pitu | nginx, µs | Pitu, µs | Pitu in % of nginx | Pitu needs |
| --- | --- | --- | ---: | ---: | ---: | --- |
| `data.json` | none | none | 131 (118 to 256) | 128 (101 to 226) | 90.2 (80.8 to 112.5) | no clear difference |
| `data.json` | gzip | gzip | 387 (344 to 453) | 314 (280 to 371) | 80.0 (77.4 to 99.5) | less in every round |
| `data.json` | gzip | zstd | 387 (344 to 453) | 175 (149 to 201) | 45.6 (40.3 to 52.3) | less in every round |
| `page.html` | none | none | 362 (324 to 399) | 300 (272 to 347) | 84.3 (72.5 to 94.7) | less in every round |
| `page.html` | gzip | gzip | 2,395 (2,157 to 2,715) | 1,744 (1,627 to 2,275) | 74.8 (63.8 to 105.5) | no clear difference |
| `page.html` | gzip | zstd | 2,395 (2,157 to 2,715) | 707 (588 to 1,620) | 30.3 (22.9 to 75.1) | less in every round |
| `app.css` | none | none | 890 (792 to 1,106) | 696 (622 to 783) | 78.2 (69.5 to 85.8) | less in every round |
| `app.css` | gzip | gzip | 6,081 (5,356 to 6,707) | 4,759 (4,309 to 5,391) | 79.2 (68.8 to 85.2) | less in every round |
| `app.css` | gzip | zstd | 6,081 (5,356 to 6,707) | 1,835 (1,601 to 2,364) | 30.3 (26.1 to 38.8) | less in every round |

### Size of an answer in bytes

| File | Original | nginx gzip | Pitu gzip | Pitu zstd |
| --- | ---: | ---: | ---: | ---: |
| `data.json` | 17,050 | 3,345 | 3,216 | 3,609 |
| `page.html` | 117,170 | 25,289 | 24,772 | 30,361 |
| `app.css` | 370,358 | 57,479 | 56,067 | 68,358 |

### Memory at the peak, 16 connections

| File | Coding | nginx, MiB | Pitu, MiB | Pitu needs |
| --- | --- | ---: | ---: | --- |
| `data.json` | none | 10.4 (10.3 to 10.4) | 7.7 (7.5 to 8.2) | less in every round |
| `data.json` | gzip | 10.7 (10.7 to 10.7) | 8.8 (8.6 to 9.0) | less in every round |
| `page.html` | none | 10.5 (10.4 to 10.5) | 8.4 (8.1 to 9.1) | less in every round |
| `page.html` | gzip | 10.8 (10.8 to 10.8) | 10.1 (9.6 to 12.2) | no clear difference |
| `app.css` | none | 11.3 (10.8 to 11.7) | 8.7 (8.2 to 9.1) | less in every round |
| `app.css` | gzip | 11.1 (11.1 to 11.6) | 13.9 (13.0 to 14.4) | more in every round |

### Memory in MiB, 256 connections that ask for `app.css` four times

| Server | Coding | Before | Peak | 15 s later | Answers without compression |
| --- | --- | ---: | ---: | ---: | ---: |
| nginx | none | 9.5 (2.5 to 9.6) | 16.9 (15.0 to 19.1) | 15.6 (15.0 to 15.8) | 0 (0 to 0) % |
| pitu | none | 6.3 (6.1 to 6.5) | 13.9 (11.5 to 14.2) | 9.5 (9.3 to 9.8) | 0 (0 to 0) % |
| nginx | gzip | 9.6 (2.5 to 9.6) | 36.8 (32.1 to 50.5) | 32.2 (19.7 to 36.8) | 0 (0 to 0) % |
| pitu | gzip | 6.3 (6.1 to 6.4) | 38.2 (37.9 to 38.4) | 9.6 (9.5 to 9.7) | 40 (39 to 45) % |
| pitu | zstd | 6.2 (6.1 to 6.4) | 29.6 (28.5 to 30.0) | 9.6 (9.6 to 9.7) | 0 (0 to 0) % |
