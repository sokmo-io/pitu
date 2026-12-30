
## Ubuntu 26.04

### Processor time of one answer

| File | Pitu | Compared with | Pitu, µs | The other, µs | Pitu in % of it | Pitu needs |
| --- | --- | --- | ---: | ---: | ---: | --- |
| `data.json` | gzip | nginx, gzip | 99 (82 to 128) | 350 (313 to 427) | 30 (21 to 35) | less in every round |
| `data.json` | gzip | nginx, prepared files, gzip | 99 (82 to 128) | 68 (57 to 90) | 144 (115 to 203) | more in every round |
| `data.json` | gzip | Pitu before, gzip | 99 (82 to 128) | 350 (301 to 418) | 29 (25 to 36) | less in every round |
| `data.json` | zstd | Pitu before, zstd | 104 (93 to 172) | 180 (170 to 215) | 58 (49 to 94) | less in every round |
| `data.json` | none | nginx, none | 120 (101 to 143) | 97 (86 to 113) | 119 (102 to 146) | more in every round |
| `data.json` | none | Pitu before, none | 120 (101 to 143) | 115 (103 to 153) | 101 (91 to 130) | no clear difference |
| `page.html` | gzip | nginx, gzip | 138 (122 to 171) | 2,356 (2,218 to 2,825) | 6 (5 to 8) | less in every round |
| `page.html` | gzip | nginx, prepared files, gzip | 138 (122 to 171) | 105 (94 to 258) | 133 (66 to 179) | no clear difference |
| `page.html` | gzip | Pitu before, gzip | 138 (122 to 171) | 1,883 (1,782 to 2,521) | 7 (7 to 9) | less in every round |
| `page.html` | zstd | Pitu before, zstd | 152 (129 to 172) | 748 (680 to 1,041) | 19 (16 to 22) | less in every round |
| `page.html` | none | nginx, none | 299 (243 to 400) | 285 (256 to 383) | 104 (89 to 118) | no clear difference |
| `page.html` | none | Pitu before, none | 299 (243 to 400) | 287 (276 to 342) | 104 (84 to 117) | no clear difference |
| `app.css` | gzip | nginx, gzip | 162 (141 to 211) | 6,034 (5,441 to 7,310) | 3 (2 to 3) | less in every round |
| `app.css` | gzip | nginx, prepared files, gzip | 162 (141 to 211) | 167 (130 to 219) | 100 (69 to 120) | no clear difference |
| `app.css` | gzip | Pitu before, gzip | 162 (141 to 211) | 4,957 (4,666 to 5,886) | 3 (3 to 4) | less in every round |
| `app.css` | zstd | Pitu before, zstd | 192 (168 to 258) | 1,978 (1,807 to 2,319) | 10 (8 to 12) | less in every round |
| `app.css` | none | nginx, none | 740 (605 to 857) | 754 (645 to 1,060) | 95 (76 to 114) | no clear difference |
| `app.css` | none | Pitu before, none | 740 (605 to 857) | 663 (611 to 821) | 109 (92 to 132) | no clear difference |

### Memory at the peak, 16 connections

| File | Pitu | Compared with | Pitu, MiB | The other, MiB | Pitu in % of it | Pitu needs |
| --- | --- | --- | ---: | ---: | ---: | --- |
| `data.json` | gzip | nginx, gzip | 9.7 (9.6 to 10.4) | 11.4 (11.2 to 11.4) | 85 (84 to 92) | less in every round |
| `data.json` | gzip | nginx, prepared files, gzip | 9.7 (9.6 to 10.4) | 11.2 (11.1 to 11.2) | 87 (85 to 93) | less in every round |
| `data.json` | gzip | Pitu before, gzip | 9.7 (9.6 to 10.4) | 9.4 (9.1 to 9.9) | 105 (97 to 111) | no clear difference |
| `page.html` | gzip | nginx, gzip | 10.1 (9.1 to 10.5) | 11.5 (11.4 to 11.6) | 88 (80 to 91) | less in every round |
| `page.html` | gzip | nginx, prepared files, gzip | 10.1 (9.1 to 10.5) | 11.2 (11.2 to 11.3) | 91 (81 to 94) | less in every round |
| `page.html` | gzip | Pitu before, gzip | 10.1 (9.1 to 10.5) | 10.2 (10.0 to 10.9) | 97 (90 to 103) | no clear difference |
| `app.css` | gzip | nginx, gzip | 9.6 (9.1 to 10.3) | 11.5 (11.5 to 11.6) | 83 (79 to 89) | less in every round |
| `app.css` | gzip | nginx, prepared files, gzip | 9.6 (9.1 to 10.3) | 11.2 (11.2 to 11.3) | 86 (81 to 92) | less in every round |
| `app.css` | gzip | Pitu before, gzip | 9.6 (9.1 to 10.3) | 15.0 (14.5 to 15.5) | 65 (59 to 67) | less in every round |

### Size of an answer in bytes

| File | Original | nginx, gzip | nginx, prepared files, gzip | Pitu before, gzip | Pitu, gzip | Pitu, zstd |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `data.json` | 17,050 | 3,345 | 3,014 | 3,216 | 2,991 | 3,609 |
| `page.html` | 117,170 | 25,289 | 23,768 | 24,772 | 24,172 | 30,070 |
| `app.css` | 370,358 | 57,479 | 52,184 | 56,067 | 53,073 | 68,095 |

Answers that left without compression: none.

### 256 connections that ask for `app.css` four times

| Server | Coding | Before, MiB | Peak, MiB | 15 s later, MiB | Processor time, µs | Answers without compression |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| nginx | none | 10.3 (10.3 to 10.4) | 16.6 (16.5 to 16.6) | 16.6 (16.5 to 16.6) | 771 (732 to 851) | — |
| nginx, prepared files | none | 10.3 (10.3 to 10.4) | 16.6 (16.5 to 16.6) | 16.6 (16.5 to 16.6) | 756 (705 to 869) | — |
| Pitu before | none | 6.3 (6.2 to 6.4) | 15.9 (11.1 to 27.2) | 9.7 (9.4 to 9.9) | 805 (737 to 905) | — |
| Pitu | none | 6.6 (6.5 to 6.9) | 15.9 (12.2 to 27.0) | 9.8 (9.6 to 10.1) | 813 (686 to 870) | — |
| nginx | gzip | 10.4 (3.3 to 10.4) | 16.9 (16.8 to 16.9) | 16.9 (16.8 to 16.9) | 6,131 (5,943 to 6,730) | 0 (0 to 0) % |
| nginx, prepared files | gzip | 10.4 (10.3 to 10.4) | 16.6 (16.5 to 16.6) | 16.6 (16.5 to 16.6) | 179 (164 to 203) | 0 (0 to 0) % |
| Pitu before | gzip | 6.3 (6.2 to 6.4) | 53.4 (52.8 to 56.0) | 9.7 (9.5 to 10.1) | 4,757 (4,243 to 5,651) | 15 (12 to 20) % |
| Pitu | gzip | 6.8 (6.6 to 6.9) | 16.2 (15.0 to 24.9) | 10.1 (9.8 to 10.1) | 215 (190 to 239) | 0 (0 to 0) % |
| Pitu before | zstd | 6.5 (6.3 to 6.5) | 39.6 (38.9 to 41.5) | 9.8 (9.7 to 10.0) | 2,178 (2,100 to 2,216) | 0 (0 to 2) % |
| Pitu | zstd | 6.5 (6.1 to 6.7) | 15.3 (14.5 to 16.1) | 10.1 (9.7 to 10.2) | 216 (194 to 259) | 0 (0 to 0) % |

## Ubuntu 24.04

### Processor time of one answer

| File | Pitu | Compared with | Pitu, µs | The other, µs | Pitu in % of it | Pitu needs |
| --- | --- | --- | ---: | ---: | ---: | --- |
| `data.json` | gzip | nginx, gzip | 118 (112 to 156) | 411 (350 to 536) | 29 (24 to 33) | less in every round |
| `data.json` | gzip | nginx, prepared files, gzip | 118 (112 to 156) | 84 (77 to 95) | 142 (131 to 164) | more in every round |
| `data.json` | gzip | Pitu before, gzip | 118 (112 to 156) | 409 (369 to 454) | 29 (26 to 35) | less in every round |
| `data.json` | zstd | Pitu before, zstd | 119 (110 to 208) | 215 (189 to 236) | 58 (51 to 88) | less in every round |
| `data.json` | none | nginx, none | 142 (122 to 178) | 113 (103 to 135) | 125 (113 to 138) | more in every round |
| `data.json` | none | Pitu before, none | 142 (122 to 178) | 146 (128 to 169) | 99 (90 to 108) | no clear difference |
| `page.html` | gzip | nginx, gzip | 169 (154 to 190) | 2,576 (2,317 to 3,556) | 7 (5 to 7) | less in every round |
| `page.html` | gzip | nginx, prepared files, gzip | 169 (154 to 190) | 125 (116 to 141) | 137 (119 to 146) | more in every round |
| `page.html` | gzip | Pitu before, gzip | 169 (154 to 190) | 2,157 (1,998 to 2,610) | 8 (7 to 9) | less in every round |
| `page.html` | zstd | Pitu before, zstd | 171 (149 to 183) | 867 (799 to 1,121) | 19 (16 to 21) | less in every round |
| `page.html` | none | nginx, none | 326 (314 to 348) | 321 (297 to 459) | 101 (71 to 110) | no clear difference |
| `page.html` | none | Pitu before, none | 326 (314 to 348) | 328 (300 to 360) | 100 (88 to 111) | no clear difference |
| `app.css` | gzip | nginx, gzip | 213 (183 to 262) | 6,760 (6,042 to 7,732) | 3 (3 to 4) | less in every round |
| `app.css` | gzip | nginx, prepared files, gzip | 213 (183 to 262) | 187 (178 to 250) | 109 (86 to 144) | no clear difference |
| `app.css` | gzip | Pitu before, gzip | 213 (183 to 262) | 5,455 (5,284 to 7,030) | 4 (3 to 5) | less in every round |
| `app.css` | zstd | Pitu before, zstd | 244 (204 to 330) | 2,471 (2,040 to 4,194) | 10 (8 to 12) | less in every round |
| `app.css` | none | nginx, none | 750 (702 to 1,585) | 845 (779 to 1,195) | 90 (69 to 198) | no clear difference |
| `app.css` | none | Pitu before, none | 750 (702 to 1,585) | 742 (698 to 1,068) | 100 (95 to 148) | no clear difference |

### Memory at the peak, 16 connections

| File | Pitu | Compared with | Pitu, MiB | The other, MiB | Pitu in % of it | Pitu needs |
| --- | --- | --- | ---: | ---: | ---: | --- |
| `data.json` | gzip | nginx, gzip | 9.3 (9.0 to 9.5) | 10.4 (10.3 to 10.4) | 90 (87 to 92) | less in every round |
| `data.json` | gzip | nginx, prepared files, gzip | 9.3 (9.0 to 9.5) | 10.2 (10.2 to 10.2) | 91 (88 to 93) | less in every round |
| `data.json` | gzip | Pitu before, gzip | 9.3 (9.0 to 9.5) | 9.2 (9.2 to 9.4) | 101 (96 to 103) | no clear difference |
| `page.html` | gzip | nginx, gzip | 9.7 (8.6 to 10.0) | 10.5 (10.5 to 10.5) | 92 (82 to 95) | less in every round |
| `page.html` | gzip | nginx, prepared files, gzip | 9.7 (8.6 to 10.0) | 10.2 (10.2 to 10.3) | 94 (84 to 97) | less in every round |
| `page.html` | gzip | Pitu before, gzip | 9.7 (8.6 to 10.0) | 11.3 (10.8 to 12.0) | 84 (79 to 90) | less in every round |
| `app.css` | gzip | nginx, gzip | 9.4 (9.1 to 10.0) | 10.5 (10.5 to 10.6) | 90 (86 to 95) | less in every round |
| `app.css` | gzip | nginx, prepared files, gzip | 9.4 (9.1 to 10.0) | 10.2 (10.2 to 10.3) | 92 (88 to 98) | less in every round |
| `app.css` | gzip | Pitu before, gzip | 9.4 (9.1 to 10.0) | 14.7 (14.5 to 15.2) | 64 (60 to 68) | less in every round |

### Size of an answer in bytes

| File | Original | nginx, gzip | nginx, prepared files, gzip | Pitu before, gzip | Pitu, gzip | Pitu, zstd |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `data.json` | 17,050 | 3,345 | 3,014 | 3,216 | 2,991 | 3,609 |
| `page.html` | 117,170 | 25,289 | 23,768 | 24,772 | 24,172 | 30,070 |
| `app.css` | 370,358 | 57,479 | 52,184 | 56,067 | 53,073 | 68,095 |

Answers that left without compression: none.

### 256 connections that ask for `app.css` four times

| Server | Coding | Before, MiB | Peak, MiB | 15 s later, MiB | Processor time, µs | Answers without compression |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| nginx | none | 9.6 (9.6 to 9.6) | 13.8 (13.8 to 13.8) | 13.8 (13.8 to 13.8) | 817 (803 to 929) | — |
| nginx, prepared files | none | 9.6 (5.1 to 9.6) | 13.8 (13.8 to 13.9) | 13.8 (13.8 to 13.9) | 799 (777 to 856) | — |
| Pitu before | none | 6.3 (6.1 to 6.4) | 23.6 (13.6 to 29.6) | 9.8 (9.4 to 9.9) | 924 (799 to 1,175) | — |
| Pitu | none | 6.5 (6.3 to 6.6) | 14.4 (12.9 to 16.0) | 9.6 (9.3 to 9.7) | 758 (716 to 949) | — |
| nginx | gzip | 5.7 (2.5 to 9.6) | 14.1 (14.1 to 14.2) | 14.1 (14.1 to 14.2) | 6,066 (5,876 to 6,572) | 0 (0 to 0) % |
| nginx, prepared files | gzip | 9.5 (4.9 to 9.6) | 13.8 (13.8 to 13.8) | 13.8 (13.8 to 13.8) | 193 (165 to 213) | 0 (0 to 0) % |
| Pitu before | gzip | 6.2 (6.2 to 6.5) | 56.7 (56.3 to 56.9) | 9.8 (9.6 to 10.1) | 4,153 (3,736 to 5,219) | 24 (18 to 30) % |
| Pitu | gzip | 6.4 (6.2 to 6.5) | 14.9 (14.1 to 15.6) | 9.6 (9.3 to 9.8) | 205 (182 to 236) | 0 (0 to 0) % |
| Pitu before | zstd | 6.3 (6.2 to 6.5) | 48.8 (47.6 to 50.6) | 9.9 (9.8 to 10.1) | 2,232 (2,189 to 3,099) | 0 (0 to 0) % |
| Pitu | zstd | 6.4 (6.2 to 6.5) | 15.4 (14.5 to 21.5) | 9.9 (9.5 to 9.9) | 247 (228 to 331) | 0 (0 to 0) % |
