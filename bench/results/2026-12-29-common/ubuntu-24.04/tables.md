## speed.jsonl

Requests per second:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 15,351 (14,327–15,938) | 18,464 (8,849–19,361) | 4,841 (3,973–5,119) | 3,859 (3,567–3,991) |
| HTTP/1.1 | 1 KB | 1,000 | 9,747 (8,982–11,070) | **12,214** (11,671–12,484) | 3,703 (3,135–3,948) | 3,158 (2,994–3,386) |
| HTTP/1.1 | 100 KB | 16 | 3,218 (3,031–3,512) | **4,585** (4,340–4,974) | 1,608 (1,491–1,705) | 1,922 (1,841–1,994) |
| HTTP/1.1 | 100 KB | 1,000 | 2,980 (2,901–3,109) | **3,939** (3,838–4,032) | 1,358 (1,292–1,479) | 1,752 (1,651–1,873) |
| HTTP/2 | 1 KB | 8 × 8 | 14,299 (13,750–16,946) | **21,505** (21,071–23,391) | 3,225 (3,120–3,464) | 2,826 (2,707–2,902) |
| HTTP/2 | 1 KB | 1,000 × 1 | 8,844 (7,722–9,414) | 9,787 (9,146–10,498) | 2,362 (2,203–2,398) | 2,298 (2,088–2,337) |
| HTTP/2 | 100 KB | 8 × 8 | 2,963 (2,652–3,158) | **3,668** (3,491–4,082) | 1,043 (1,028–1,071) | 1,274 (1,140–1,344) |
| HTTP/2 | 100 KB | 1,000 × 1 | 2,673 (2,423–2,771) | **3,146** (3,061–3,194) | 723 (593–767) | 1,125 (908–1,185) |

Requests in percent of nginx in the same round:

| Protocol | Answer | Connections | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 118 (58–127) | 32 (26–34) | 25 (23–27) |
| HTTP/1.1 | 1 KB | 1,000 | 124 (110–138) | 37 (35–41) | 32 (30–35) |
| HTTP/1.1 | 100 KB | 16 | 144 (131–153) | 49 (44–56) | 60 (55–63) |
| HTTP/1.1 | 100 KB | 1,000 | 133 (123–135) | 46 (42–50) | 58 (54–61) |
| HTTP/2 | 1 KB | 8 × 8 | 150 (128–164) | 22 (19–25) | 20 (16–20) |
| HTTP/2 | 1 KB | 1,000 × 1 | 113 (99–121) | 26 (25–31) | 26 (23–30) |
| HTTP/2 | 100 KB | 8 × 8 | 123 (116–154) | 35 (34–39) | 43 (39–49) |
| HTTP/2 | 100 KB | 1,000 × 1 | 116 (112–131) | 27 (22–32) | 41 (34–49) |

p99 in percent of nginx in the same round:

| Protocol | Answer | Connections | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 97 (87–370) | 459 (417–783) | 948 (870–1,034) |
| HTTP/1.1 | 1 KB | 1,000 | 143 (92–163) | 4,565 (692–7,778) | 600 (431–629) |
| HTTP/1.1 | 100 KB | 16 | 73 (68–84) | 775 (712–904) | 306 (283–334) |
| HTTP/1.1 | 100 KB | 1,000 | 203 (183–228) | 3,600 (2,240–5,091) | 498 (415–527) |
| HTTP/2 | 1 KB | 8 × 8 | 72 (61–89) | 993 (793–1,067) | 735 (589–859) |
| HTTP/2 | 1 KB | 1,000 × 1 | 179 (149–227) | 1,151 (721–1,498) | 830 (703–986) |
| HTTP/2 | 100 KB | 8 × 8 | 97 (81–105) | 420 (393–434) | 332 (267–383) |
| HTTP/2 | 100 KB | 1,000 × 1 | 279 (238–326) | 1,112 (520–2,314) | 914 (602–1,042) |

p50 / p99 in milliseconds, with the range of the p99:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 1.0 / 1.4 (1.3–1.5) | 0.8 / 1.3 (1.2–5.4) | 3.1 / 6.2 (6.0–12) | 3.5 / 13 (13–14) |
| HTTP/1.1 | 1 KB | 1,000 | 54 / 70 (67–91) | 81 / 98 (84–114) | 81 / 3,375 (631–5,374) | 303 / 422 (393–438) |
| HTTP/1.1 | 100 KB | 16 | 4.9 / 6.3 (5.8–7.0) | 3.5 / **4.7** (4.4–5.1) | 6.5 / 50 (47–58) | 7.3 / 20 (19–20) |
| HTTP/1.1 | 100 KB | 1,000 | 90 / **147** (133–166) | 254 / 303 (279–303) | 184 / 5,636 (2,982–6,881) | 582 / 688 (631–762) |
| HTTP/2 | 1 KB | 8 × 8 | 4.5 / 5.5 (5.2–7.3) | 2.9 / **4.4** (3.7–4.8) | 18 / 55 (51–57) | 20 / 41 (40–45) |
| HTTP/2 | 1 KB | 1,000 × 1 | 53 / **69** (64–76) | 100 / 123 (105–154) | 180 / 823 (524–958) | 430 / 573 (532–631) |
| HTTP/2 | 100 KB | 8 × 8 | 22 / 26 (24–29) | 17 / 25 (23–29) | 59 / 112 (103–115) | 49 / 85 (78–95) |
| HTTP/2 | 100 KB | 1,000 × 1 | 96 / **133** (122–170) | 315 / 360 (344–434) | 338 / 1,499 (885–3,080) | 893 / 1,130 (1,024–1,409) |

p99.9 / average that follows from the connections and the requests, in milliseconds:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 1.6 / 1.0 | 2.0 / 0.9 | 8.6 / 3.3 | 16 / 4.1 |
| HTTP/1.1 | 1 KB | 1,000 | 7,143 / 103 | 101 / 82 | 7,864 / 270 | 438 / 317 |
| HTTP/1.1 | 100 KB | 16 | 8.2 / 5.0 | 5.3 / 3.5 | 79 / 10.0 | 24 / 8.3 |
| HTTP/1.1 | 100 KB | 1,000 | 7,733 / 336 | 324 / 254 | 8,192 / 736 | 696 / 571 |
| HTTP/2 | 1 KB | 8 × 8 | 7.1 / 4.5 | 5.8 / 3.0 | 71 / 20 | 51 / 23 |
| HTTP/2 | 1 KB | 1,000 × 1 | 80 / 113 | 125 / 102 | 1,688 / 423 | 594 / 435 |
| HTTP/2 | 100 KB | 8 × 8 | 27 / 22 | 29 / 17 | 141 / 61 | 96 / 50 |
| HTTP/2 | 100 KB | 1,000 × 1 | 160 / 374 | 369 / 318 | 1,679 / 1,383 | 1,163 / 889 |

Memory in MiB during these runs:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 12 (12–13) | **7.5** (7.4–7.5) | 17 (16–18) | 51 (51–52) |
| HTTP/1.1 | 1 KB | 1,000 | **25** (24–25) | 26 (25–26) | 134 (92–175) | 180 (177–185) |
| HTTP/1.1 | 100 KB | 16 | 13 (13–13) | **8.6** (8.5–8.7) | 17 (17–17) | 51 (51–52) |
| HTTP/1.1 | 100 KB | 1,000 | **19** (19–20) | 29 (28–30) | 124 (101–168) | 180 (170–183) |
| HTTP/2 | 1 KB | 8 × 8 | 13 (13–13) | **7.9** (7.9–8.0) | 23 (22–23) | 54 (54–55) |
| HTTP/2 | 1 KB | 1,000 × 1 | 36 (35–37) | 36 (36–37) | 181 (139–188) | 193 (186–197) |
| HTTP/2 | 100 KB | 8 × 8 | 14 (14–14) | 14 (13–14) | 36 (34–37) | 62 (61–63) |
| HTTP/2 | 100 KB | 1,000 × 1 | **26** (25–26) | 94 (88–113) | 182 (158–198) | 225 (220–231) |

Rounds that count: h1:1:16:1: nginx 7, Pitu 7, Apache 7, Caddy 7; h1:1:1000:1: nginx 7, Pitu 7, Apache 7, Caddy 7; h1:100:16:1: nginx 7, Pitu 7, Apache 7, Caddy 7; h1:100:1000:1: nginx 7, Pitu 7, Apache 6, Caddy 7; h2:1:8:8: nginx 7, Pitu 7, Apache 6, Caddy 7; h2:1:1000:1: nginx 6, Pitu 7, Apache 6, Caddy 6; h2:100:8:8: nginx 7, Pitu 7, Apache 5, Caddy 7; h2:100:1000:1: nginx 7, Pitu 7, Apache 6, Caddy 7
324 runs, 108 do not count: 99 web server, 9 load

## steady.jsonl

Requests per second:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 1,000 (1,000–1,000) | 1,000 (1,000–1,000) | **1,072** (1,002–1,137) | 1,000 (1,000–1,000) |
| HTTP/2 | 1 KB | 1,000 × 1 | 1,000 (1,000–1,000) | 1,000 (1,000–1,000) | 1,013 (793–1,212) | 1,000 (1,000–1,009) |

Requests in percent of nginx in the same round:

| Protocol | Answer | Connections | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 100 (100–100) | 108 (100–114) | 100 (100–100) |
| HTTP/2 | 1 KB | 1,000 × 1 | 100 (100–100) | 101 (79–121) | 100 (100–101) |

p99 in percent of nginx in the same round:

| Protocol | Answer | Connections | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 144 (55–180) | 289,458 (80,168–479,532) | 344 (241–556) |
| HTTP/2 | 1 KB | 1,000 × 1 | 88 (63–344) | 403,831 (125,289–646,737) | 2,045 (486–7,882) |

p50 / p99 in milliseconds, with the range of the p99:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 0.3 / 1.1 (0.7–1.2) | 0.3 / 1.0 (0.6–1.5) | 4.4 / 2,867 (975–3,277) | 0.6 / 3.6 (2.4–4.6) |
| HTTP/2 | 1 KB | 1,000 × 1 | 0.4 / 1.1 (0.7–2.4) | 0.4 / 1.2 (0.7–2.5) | 1,245 / 4,784 (852–4,915) | 0.7 / 28 (6.5–60) |

p99.9 / average that follows from the connections and the requests, in milliseconds:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 2.9 / 1,000 | 2.8 / 1,000 | 3,326 / 933 | 7.9 / 1,000 |
| HTTP/2 | 1 KB | 1,000 × 1 | 4.6 / 1,000 | 4.1 / 1,000 | 5,374 / 987 | 48 / 1,000 |

Memory in MiB during these runs:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 27 (27–27) | **16** (16–16) | 180 (120–190) | 153 (144–164) |
| HTTP/2 | 1 KB | 1,000 × 1 | 33 (33–33) | **32** (32–32) | 308 (208–321) | 146 (138–156) |

Rounds that count: h1:1:1000:1:1000: nginx 4, Pitu 5, Apache 6, Caddy 7; h2:1:1000:1:1000: nginx 6, Pitu 7, Apache 5, Caddy 5
113 runs, 68 do not count: 68 web server, 0 load

## uploads.jsonl

Requests per second:

| Protocol | Answer | Connections | nginx | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 1,964 (1,860–2,067) | 4,463 (3,779–4,610) | 2,624 (2,432–2,815) | 4,284 (3,756–4,459) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 1,846 (1,503–1,917) | **4,090** (3,825–4,219) | 3,674 (3,484–3,784) | 3,777 (3,404–3,966) |

Requests in percent of nginx, in memory in the same round:

| Protocol | Answer | Connections | nginx | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 44 (43–53) | 59 (56–67) | 100 (83–110) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 45 (38–49) | 89 (86–93) | 93 (82–98) |

p99 in percent of nginx, in memory in the same round:

| Protocol | Answer | Connections | nginx | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 684 (598–775) | 181 (163–196) | 87 (80–129) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 335 (256–1,702) | 102 (91–115) | 107 (75–128) |

Requests in percent of nginx in the same round:

| Protocol | Answer | Connections | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 228 (188–235) | 132 (126–146) | 213 (195–237) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 222 (206–266) | 199 (187–234) | 209 (197–226) |

p99 in percent of nginx in the same round:

| Protocol | Answer | Connections | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 15 (13–17) | 27 (24–28) | 13 (12–17) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 30 (6–39) | 31 (6–36) | 29 (6–34) |

p50 / p99 in milliseconds, with the range of the p99:

| Protocol | Answer | Connections | nginx | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 6.9 / 47 (47–48) | 3.5 / 6.9 (6.2–7.9) | 5.8 / 12 (12–13) | 3.6 / 6.1 (5.8–8.0) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 30 / 77 (75–410) | 16 / 24 (22–30) | 17 / 24 (23–28) | 17 / 23 (22–30) |

p99.9 / average that follows from the connections and the requests, in milliseconds:

| Protocol | Answer | Connections | nginx | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 52 / 8.1 | 8.3 / 3.6 | 14 / 6.1 | 7.2 / 3.7 |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 83 / 35 | 30 / 16 | 28 / 17 | 28 / 17 |

Memory in MiB during these runs:

| Protocol | Answer | Connections | nginx | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 13 (13–13) | 14 (14–14) | 13 (13–13) | **9.6** (9.6–9.8) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 14 (14–14) | 20 (20–20) | 18 (18–18) | **13** (12–14) |

Rounds that count: h1:1up100:16:1: nginx 6, nginx, in memory 7, nginx, passed on 7, Pitu 7; h2:1up100:8:8: nginx 6, nginx, in memory 7, nginx, passed on 7, Pitu 7
82 runs, 28 do not count: 27 web server, 1 load

## memory.jsonl

| Case | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- |
| 1 site, no connection | 11.4 (11.4–11.4) | **6.0** (5.9–6.0) | 10.8 (10.7–10.8) | 44.1 (44.0–44.7) |
| 1,000 quiet HTTP/1.1 connections | 26.6 (26.6–27.0) | **14.5** (14.1–15.0) | 117.9 (116.9–117.9) | 85.0 (82.3–86.5) |
| 1,000 quiet HTTP/2 connections | 32.1 (32.0–32.1) | **31.3** (31.2–31.3) | 200.9 (200.7–201.1) | 91.7 (91.5–94.7) |
| HTTP/2, 1 KB, 1,000 × 1, full load | 51.0 (50.9–51.3) | **39.7** (39.7–39.8) | 240.3 (240.3–240.3) | 194.0 (194.0–194.0) |
| One minute later | 50.4 (49.1–50.7) | **10.7** (10.5–11.0) | 198.3 (198.3–198.3) | 194.0 (194.0–194.0) |
| HTTP/2, 100 KB, 1,000 × 1, full load | **34.6** (33.7–35.2) | 105.6 (105.1–106.1) | 289.9 (284.8–294.2) | 254.0 (247.4–257.3) |
| One minute later | 33.7 (32.9–34.5) | **11.7** (11.3–12.1) | 212.8 (195.7–257.9) | 254.0 (247.4–257.3) |
| HTTP/1.1, 1 KB, 1,000, full load | 32.5 (31.7–33.1) | **27.3** (26.9–27.3) | 178.8 (178.7–178.9) | 187.1 (185.0–189.3) |
| One minute later | 32.5 (31.7–33.1) | **9.6** (9.6–10.0) | 178.2 (173.0–183.5) | 160.5 (135.9–185.0) |
| HTTP/1.1, 100 KB, 1,000, full load | **24.3** (24.1–24.4) | 30.0 (30.0–32.0) | 211.6 (161.8–212.3) | 187.0 (186.0–188.0) |
| One minute later | 24.1 (23.3–24.4) | **10.2** (10.0–10.4) | 205.2 (154.2–206.4) | 187.1 (186.1–188.0) |

Runs that count: sites:1: 3, 3, 3, 3; idle:h1:1000: 3, 3, 3, 3; idle:h2:1000: 3, 3, 3, 3; full:h2:1:1000:1: 3, 2, 1, 1; full:h2:100:1000:1: 3, 2, 3, 3; full:h1:1:1000:1: 3, 3, 2, 2; full:h1:100:1000:1: 3, 3, 3, 2

## reload.jsonl

| Ten reloads | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- |
| Requests lost, HTTP/1.1 | 0 (0–0) | 0 (0–0) | 0 (0–0) | 0 (0–0) |
| Requests lost, HTTP/2 | 0 (0–0) | 0 (0–0) | 0 (0–0) | 0 (0–0) |
| Requests sent again, HTTP/1.1 | 155 (131–179) | **0** (0–0) | 297 (151–469) | 288 (242–314) |
| Requests sent again, HTTP/2 | 210 (207–212) | **0** (0–0) | 607 (602–612) | 290 (286–321) |
| Connections closed, HTTP/1.1 | 1,000 (1,000–1,000) | **0** (0–0) | 1,214 (1,134–1,904) | 1,000 (1,000–1,000) |
| Connections closed, HTTP/2 | 1,000 (1,000–1,000) | **0** (0–0) | 1,258 (1,252–1,263) | 1,000 (1,000–1,000) |
| p99 without a reload in ms, HTTP/1.1 | 1.1 (0.8–1.4) | 0.8 (0.8–0.8) | 12 (2.1–22) | 12 (11–18) |
| p99 with ten reloads in ms, HTTP/1.1 | 71 (68–75) | **1.3** (0.8–1.4) | 3,899 (2,195–4,784) | 116 (105–123) |
| p99 without a reload in ms, HTTP/2 | **0.9** (0.9–0.9) | 2.8 (2.5–3.1) | 14 (13–15) | 86 (61–93) |
| p99 with ten reloads in ms, HTTP/2 | 78 (74–82) | **2.2** (2.2–2.2) | 10,420 (10,224–10,617) | 217 (182–291) |
| Answers of 40,000 requests, HTTP/1.1 | 40,001 (40,000–40,002) | 40,004 (40,002–40,004) | 39,999 (33,782–40,000) | 40,002 (40,001–40,006) |
| Answers of 40,000 requests, HTTP/2 | 40,001 (40,000–40,002) | 40,002 (40,002–40,002) | 21,244 (20,867–21,620) | 40,001 (39,992–40,009) |

Runs that count: h1 0 nginx 2, h1 10 nginx 2, h1 0 Pitu 2, h1 10 Pitu 3, h1 10 Apache 3, h1 0 Caddy 3, h1 10 Caddy 3, h2 0 nginx 2, h2 10 nginx 2, h2 0 Pitu 2, h2 0 Apache 2, h2 10 Apache 2, h2 0 Caddy 3, h2 10 Caddy 3, h1 0 Apache 2, h2 10 Pitu 1
