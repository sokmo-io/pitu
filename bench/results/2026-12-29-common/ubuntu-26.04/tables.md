## speed.jsonl

Requests per second:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 13,175 (8,566–14,378) | **15,638** (14,790–16,387) | 4,122 (3,732–4,344) | 3,319 (3,279–3,696) |
| HTTP/1.1 | 1 KB | 1,000 | 9,352 (8,025–9,987) | **11,778** (9,815–12,285) | 3,448 (2,960–3,589) | 2,993 (2,754–3,202) |
| HTTP/1.1 | 100 KB | 16 | 2,938 (2,736–3,239) | **3,836** (3,588–4,015) | 1,486 (1,462–1,611) | 1,692 (1,678–1,822) |
| HTTP/1.1 | 100 KB | 1,000 | 2,771 (2,582–2,938) | **3,654** (3,183–3,784) | 1,184 (1,124–1,287) | 1,660 (1,605–1,796) |
| HTTP/2 | 1 KB | 8 × 8 | 13,376 (11,463–14,696) | **20,046** (19,677–20,930) | 3,038 (2,717–3,285) | 2,594 (2,486–2,764) |
| HTTP/2 | 1 KB | 1,000 × 1 | 8,265 (7,526–8,893) | **9,279** (8,812–9,665) | 2,138 (2,097–2,156) | 2,211 (2,094–2,341) |
| HTTP/2 | 100 KB | 8 × 8 | 2,088 (2,009–2,228) | **3,600** (3,360–3,878) | 1,044 (1,009–1,091) | 1,278 (1,217–1,323) |
| HTTP/2 | 100 KB | 1,000 × 1 | 2,477 (2,390–2,762) | **2,791** (2,651–2,952) | 657 (558–695) | 1,066 (832–1,083) |

Requests in percent of nginx in the same round:

| Protocol | Answer | Connections | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 122 (103–173) | 31 (29–51) | 25 (24–39) |
| HTTP/1.1 | 1 KB | 1,000 | 126 (103–149) | 38 (30–45) | 33 (28–37) |
| HTTP/1.1 | 100 KB | 16 | 137 (113–140) | 53 (45–57) | 61 (52–61) |
| HTTP/1.1 | 100 KB | 1,000 | 129 (114–142) | 42 (38–50) | 61 (55–63) |
| HTTP/2 | 1 KB | 8 × 8 | 150 (137–172) | 23 (20–26) | 19 (18–20) |
| HTTP/2 | 1 KB | 1,000 × 1 | 109 (103–117) | 25 (24–27) | 26 (24–29) |
| HTTP/2 | 100 KB | 8 × 8 | 170 (161–184) | 49 (47–50) | 61 (58–63) |
| HTTP/2 | 100 KB | 1,000 × 1 | 111 (102–120) | 26 (21–27) | 41 (34–42) |

p99 in percent of nginx in the same round:

| Protocol | Answer | Connections | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 86 (63–112) | 479 (170–585) | 768 (305–844) |
| HTTP/1.1 | 1 KB | 1,000 | 158 (97–191) | 2,464 (277–3,976) | 630 (477–732) |
| HTTP/1.1 | 100 KB | 16 | 79 (65–163) | 428 (364–551) | 239 (221–293) |
| HTTP/1.1 | 100 KB | 1,000 | 178 (134–210) | 2,268 (1,864–4,253) | 428 (306–496) |
| HTTP/2 | 1 KB | 8 × 8 | 71 (44–86) | 708 (493–994) | 699 (404–809) |
| HTTP/2 | 1 KB | 1,000 × 1 | 182 (125–267) | 1,371 (942–1,448) | 676 (503–822) |
| HTTP/2 | 100 KB | 8 × 8 | 56 (50–88) | 253 (237–309) | 200 (165–224) |
| HTTP/2 | 100 KB | 1,000 × 1 | 270 (178–306) | 1,617 (800–2,420) | 736 (631–982) |

p50 / p99 in milliseconds, with the range of the p99:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 1.2 / 1.9 (1.7–5.1) | 1.0 / 1.7 (1.6–3.5) | 3.5 / 9.7 (8.7–11) | 4.0 / 15 (14–16) |
| HTTP/1.1 | 1 KB | 1,000 | 53 / 75 (67–96) | 82 / 106 (93–150) | 60 / 2,032 (184–2,982) | 322 / 455 (426–492) |
| HTTP/1.1 | 100 KB | 16 | 5.3 / 9.2 (7.8–10.0) | 4.0 / 7.3 (6.1–13) | 7.7 / 38 (36–43) | 8.6 / 22 (20–23) |
| HTTP/1.1 | 100 KB | 1,000 | 95 / **176** (162–236) | 274 / 315 (307–463) | 59 / 4,588 (3,244–6,881) | 610 / 745 (713–803) |
| HTTP/2 | 1 KB | 8 × 8 | 4.7 / 7.1 (5.9–12) | 3.1 / **5.0** (4.5–5.6) | 19 / 57 (50–63) | 22 / 48 (45–50) |
| HTTP/2 | 1 KB | 1,000 × 1 | 56 / **86** (75–119) | 104 / 143 (122–205) | 117 / 1,081 (705–1,245) | 451 / 614 (582–639) |
| HTTP/2 | 100 KB | 8 × 8 | 30 / 42 (38–58) | 18 / **26** (23–36) | 60 / 105 (98–119) | 49 / 86 (83–95) |
| HTTP/2 | 100 KB | 1,000 × 1 | 96 / **164** (141–223) | 352 / 401 (393–557) | 270 / 2,556 (1,458–3,965) | 918 / 1,130 (1,098–1,589) |

p99.9 / average that follows from the connections and the requests, in milliseconds:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 2.8 / 1.2 | 3.1 / 1.0 | 15 / 3.9 | 20 / 4.8 |
| HTTP/1.1 | 1 KB | 1,000 | 7,143 / 107 | 111 / 85 | 7,766 / 290 | 465 / 334 |
| HTTP/1.1 | 100 KB | 16 | 12 / 5.4 | 13 / 4.2 | 58 / 11 | 27 / 9.5 |
| HTTP/1.1 | 100 KB | 1,000 | 7,799 / 361 | 336 / 274 | 7,799 / 845 | 754 / 603 |
| HTTP/2 | 1 KB | 8 × 8 | 9.6 / 4.8 | 7.2 / 3.2 | 71 / 21 | 55 / 25 |
| HTTP/2 | 1 KB | 1,000 × 1 | 91 / 121 | 145 / 108 | 1,393 / 468 | 639 / 452 |
| HTTP/2 | 100 KB | 8 × 8 | 47 / 31 | 29 / 18 | 134 / 61 | 102 / 50 |
| HTTP/2 | 100 KB | 1,000 × 1 | 182 / 404 | 408 / 358 | 3,637 / 1,522 | 1,196 / 938 |

Memory in MiB during these runs:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 14 (14–14) | **7.5** (7.4–7.6) | 19 (19–19) | 52 (51–52) |
| HTTP/1.1 | 1 KB | 1,000 | 30 (30–31) | **26** (25–26) | 116 (102–174) | 183 (180–186) |
| HTTP/1.1 | 100 KB | 16 | 15 (15–16) | **8.7** (8.6–8.8) | 19 (19–19) | 52 (51–52) |
| HTTP/1.1 | 100 KB | 1,000 | 30 (28–33) | 29 (28–30) | 172 (107–174) | 181 (175–191) |
| HTTP/2 | 1 KB | 8 × 8 | 15 (14–15) | **7.9** (7.8–7.9) | 24 (24–25) | 55 (55–56) |
| HTTP/2 | 1 KB | 1,000 × 1 | 41 (40–46) | **37** (36–37) | 137 (134–160) | 189 (185–193) |
| HTTP/2 | 100 KB | 8 × 8 | 18 (18–19) | **14** (13–14) | 37 (36–37) | 63 (62–64) |
| HTTP/2 | 100 KB | 1,000 × 1 | **32** (31–33) | 85 (77–92) | 158 (141–195) | 223 (216–228) |

Rounds that count: h1:1:16:1: nginx 7, Pitu 7, Apache 6, Caddy 7; h1:1:1000:1: nginx 7, Pitu 7, Apache 6, Caddy 6; h1:100:16:1: nginx 7, Pitu 7, Apache 7, Caddy 7; h1:100:1000:1: nginx 7, Pitu 6, Apache 5, Caddy 6; h2:1:8:8: nginx 7, Pitu 6, Apache 4, Caddy 5; h2:1:1000:1: nginx 7, Pitu 5, Apache 3, Caddy 5; h2:100:8:8: nginx 7, Pitu 7, Apache 4, Caddy 6; h2:100:1000:1: nginx 7, Pitu 6, Apache 4, Caddy 5
397 runs, 204 do not count: 189 web server, 15 load

## steady.jsonl

Requests per second:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 1,000 (1,000–1,000) | 1,000 (1,000–1,000) | **1,088** (1,058–1,121) | 1,000 (1,000–1,000) |
| HTTP/2 | 1 KB | 1,000 × 1 | 1,000 (1,000–1,000) | 1,000 (1,000–1,000) | 1,128 (842–1,162) | 1,000 (1,000–1,000) |

Requests in percent of nginx in the same round:

| Protocol | Answer | Connections | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 100 (100–100) | 108 (106–112) | 100 (100–100) |
| HTTP/2 | 1 KB | 1,000 × 1 | 100 (100–100) | 113 (84–116) | 100 (100–100) |

p99 in percent of nginx in the same round:

| Protocol | Answer | Connections | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 115 (44–148) | 276,945 (231,619–491,520) | 515 (286–1,149) |
| HTTP/2 | 1 KB | 1,000 × 1 | 145 (63–243) | 224,759 (154,891–460,012) | 2,100 (272–2,765) |

p50 / p99 in milliseconds, with the range of the p99:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 0.3 / 0.8 (0.7–1.3) | 0.3 / 0.8 (0.6–1.1) | 0.8 / 3,441 (1,950–4,522) | 0.6 / 3.8 (2.7–8.0) |
| HTTP/2 | 1 KB | 1,000 × 1 | 0.4 / 1.7 (1.0–2.2) | 0.4 / 2.4 (1.2–2.6) | 117 / 3,736 (2,949–4,784) | 0.8 / 33 (5.2–50) |

p99.9 / average that follows from the connections and the requests, in milliseconds:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 2.4 / 1,000 | 3.1 / 1,000 | 3,654 / 919 | 7.9 / 1,000 |
| HTTP/2 | 1 KB | 1,000 × 1 | 4.8 / 1,000 | 5.4 / 1,000 | 4,211 / 886 | 49 / 1,000 |

Memory in MiB during these runs:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 35 (35–35) | **16** (16–17) | 190 (132–200) | 153 (145–162) |
| HTTP/2 | 1 KB | 1,000 × 1 | 42 (41–42) | **32** (32–32) | 308 (214–318) | 148 (138–160) |

Rounds that count: h1:1:1000:1:1000: nginx 6, Pitu 5, Apache 4, Caddy 5; h2:1:1000:1:1000: nginx 5, Pitu 5, Apache 4, Caddy 5
131 runs, 92 do not count: 91 web server, 1 load

## uploads.jsonl

Requests per second:

| Protocol | Answer | Connections | nginx | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 1,856 (1,742–1,941) | 3,902 (3,411–4,112) | 2,504 (2,079–2,564) | 3,443 (3,362–3,838) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 1,930 (1,869–1,965) | **3,794** (3,262–3,955) | 3,101 (2,160–3,360) | 3,324 (2,963–3,697) |

Requests in percent of nginx, in memory in the same round:

| Protocol | Answer | Connections | nginx | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 49 (47–54) | 62 (51–75) | 90 (83–113) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 52 (50–57) | 79 (66–91) | 91 (83–97) |

p99 in percent of nginx, in memory in the same round:

| Protocol | Answer | Connections | nginx | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 600 (531–602) | 167 (141–253) | 96 (73–123) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 308 (264–316) | 129 (98–236) | 113 (90–120) |

Requests in percent of nginx in the same round:

| Protocol | Answer | Connections | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 206 (184–215) | 136 (122–144) | 188 (180–195) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 194 (175–201) | 155 (116–170) | 166 (159–189) |

p99 in percent of nginx in the same round:

| Protocol | Answer | Connections | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 17 (17–19) | 27 (26–29) | 16 (14–17) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 32 (32–38) | 43 (38–89) | 37 (35–45) |

p50 / p99 in milliseconds, with the range of the p99:

| Protocol | Answer | Connections | nginx | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 7.3 / 48 (48–49) | 4.0 / 8.0 (7.1–9.0) | 6.0 / 13 (13–19) | 4.5 / 8.0 (6.3–8.7) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 31 / 76 (72–77) | 17 / 25 (22–28) | 20 / 30 (28–64) | 19 / 27 (25–33) |

p99.9 / average that follows from the connections and the requests, in milliseconds:

| Protocol | Answer | Connections | nginx | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 52 / 8.6 | 10 / 4.1 | 17 / 6.4 | 13 / 4.6 |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 83 / 33 | 35 / 17 | 38 / 21 | 38 / 19 |

Memory in MiB during these runs:

| Protocol | Answer | Connections | nginx | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 14 (14–14) | 15 (14–16) | 14 (14–14) | **9.7** (9.3–10) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 16 (16–16) | 20 (20–21) | 19 (18–19) | **13** (13–14) |

Rounds that count: h1:1up100:16:1: nginx 4, nginx, in memory 6, nginx, passed on 7, Pitu 7; h2:1up100:8:8: nginx 4, nginx, in memory 5, nginx, passed on 7, Pitu 7
108 runs, 61 do not count: 58 web server, 3 load

## memory.jsonl

| Case | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- |
| 1 site, no connection | 12.4 (12.2–12.4) | **6.2** (6.1–6.2) | 12.0 (11.8–12.1) | 44.7 (44.4–45.0) |
| 1,000 quiet HTTP/1.1 connections | 35.0 (34.8–35.5) | **14.2** (14.1–14.4) | 126.1 (125.8–126.3) | 85.4 (84.7–87.5) |
| 1,000 quiet HTTP/2 connections | 40.6 (40.5–40.6) | **31.3** (31.1–31.5) | 209.9 (209.3–210.3) | 93.0 (92.7–94.6) |
| HTTP/2, 1 KB, 1,000 × 1, full load | 59.0 (58.6–59.2) | 39.6 (39.5–39.7) | 228.5 (219.0–238.1) | ? |
| One minute later | 58.4 (57.5–58.4) | 10.7 (10.4–11.0) | 204.5 (179.1–229.9) | ? |
| HTTP/2, 100 KB, 1,000 × 1, full load | 54.3 (48.8–59.8) | 112.1 (98.2–117.9) | ? | 257.2 (254.6–262.7) |
| One minute later | 50.9 (45.7–56.0) | 11.7 (11.5–12.5) | ? | 257.2 (256.9–262.8) |
| HTTP/1.1, 1 KB, 1,000, full load | 41.2 (40.6–41.4) | **28.4** (27.6–29.6) | 181.8 (175.3–188.3) | 188.2 (188.2–188.2) |
| One minute later | 40.6 (40.4–41.4) | **9.6** (9.4–9.9) | 183.6 (165.9–201.4) | 160.3 (160.3–160.3) |
| HTTP/1.1, 100 KB, 1,000, full load | 41.2 (40.9–43.0) | **29.7** (29.3–31.0) | 214.2 (194.5–214.5) | 190.1 (188.3–190.2) |
| One minute later | 39.0 (35.0–39.2) | **10.1** (10.0–10.5) | 203.4 (186.8–207.7) | 186.9 (141.6–188.3) |

Runs that count: sites:1: 3, 3, 3, 3; idle:h1:1000: 3, 3, 3, 3; idle:h2:1000: 3, 3, 3, 3; full:h2:1:1000:1: 3, 2, 2, 0; full:h2:100:1000:1: 2, 3, 0, 3; full:h1:1:1000:1: 3, 3, 2, 1; full:h1:100:1000:1: 3, 3, 3, 3

## reload.jsonl

| Ten reloads | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- |
| Requests lost, HTTP/1.1 | ? | 0 (0–0) | 0 (0–0) | 0 (0–0) |
| Requests lost, HTTP/2 | 0 (0–0) | 0 (0–0) | 0 (0–0) | 0 (0–0) |
| Requests sent again, HTTP/1.1 | ? | 0 (0–0) | 166 (116–217) | 338 (297–378) |
| Requests sent again, HTTP/2 | 228 (226–230) | **0** (0–0) | 272 (233–312) | 463 (463–463) |
| Connections closed, HTTP/1.1 | ? | 0 (0–0) | 1,124 (1,064–1,184) | 1,000 (1,000–1,000) |
| Connections closed, HTTP/2 | 1,000 (1,000–1,000) | **0** (0–0) | 1,112 (1,106–1,118) | 1,000 (1,000–1,000) |
| p99 without a reload in ms, HTTP/1.1 | 1.0 (0.9–1.1) | ? | 1.6 (1.6–1.6) | 17 (17–17) |
| p99 with ten reloads in ms, HTTP/1.1 | ? | 0.8 (0.8–0.8) | 7,897 (7,012–8,782) | 142 (124–160) |
| p99 without a reload in ms, HTTP/2 | 2.5 (1.4–2.6) | **1.0** (1.0–1.0) | 27 (26–213) | 224 (154–295) |
| p99 with ten reloads in ms, HTTP/2 | 71 (69–73) | **2.1** (1.1–3.0) | 12,583 (12,321–12,845) | 885 (885–885) |
| Answers of 40,000 requests, HTTP/1.1 | ? | 40,004 (40,004–40,004) | 28,442 (26,222–30,661) | 40,000 (39,998–40,003) |
| Answers of 40,000 requests, HTTP/2 | 40,003 (40,002–40,004) | 40,003 (40,002–40,004) | 16,280 (15,967–16,594) | 38,523 (38,523–38,523) |

Runs that count: h1 0 nginx 2, h1 10 Apache 2, h1 10 Caddy 2, h2 0 nginx 3, h2 0 Apache 3, h1 10 Pitu 1, h1 0 Apache 1, h1 0 Caddy 1, h2 10 nginx 2, h2 0 Pitu 2, h2 10 Pitu 2, h2 10 Apache 2, h2 0 Caddy 2, h2 10 Caddy 1, h1 10 nginx 0, h1 0 Pitu 0
