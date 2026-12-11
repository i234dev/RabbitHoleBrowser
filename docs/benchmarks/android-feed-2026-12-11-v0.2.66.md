# Android synthetic feed: RabbitHole 0.2.66 candidate (11 December 2026)

Galaxy S8 SM-G950F, Android 9, effective viewport 1080 × 2220, connected
over USB. Battery temperature ranged from 35.0 to 35.9 °C. Both APKs used
software composition and the fast video path. Each run started a new browser
process and opened a new feed while keeping a profile with more than a
hundred tabs. The tab count varied between runs. The installed APK version
and checksum were verified before and after each run. The same historical
crash banner was visible in the third-gesture capture of both APKs in
pairs two and three. The first pair's capture showed the feed without it.

The local feed fixture has up to 200 posts, a sticky header, a fixed bar,
and local images and videos. After 20 s of preload, the driver sent ten
1,000 px gestures over 600 ms each, then ten 1,200 px gestures over 120 ms
each in each direction. The three pairs ran in base–candidate,
candidate–base, and base–candidate order. The analysis counts each logged
interval once when phases overlap. A frame with incomplete coverage is a
redraw whose painted canvas leaves part of the viewport outside its bounds.

| Phase | Median FPS, base → candidate | Median frames with incomplete coverage | Paired coverage change, median [min–max] |
| --- | ---: | ---: | ---: |
| Slow | 29.8 → 39.8 | 1.1% → 0.8% | −0.4 pp [−0.6 to +0.8] |
| Fast forward | 37.7 → 38.5 | 28.4% → 34.2% | +5.8 pp [+5.6 to +17.9] |
| Fast return | 45.9 → 40.0 | 30.1% → 27.2% | −4.6 pp [−21.2 to −2.9] |

The candidate had more incomplete frames during fast forward scroll and
fewer during the return in all three pairs. These results describe the
synthetic feed on one phone and profile.

| APK source revision | SHA-256 |
| --- | --- |
| `5d5d6100` | `3dc2194a3a87424486eb6404aca4aa805135885977b2ac649cdf7a2a32783b67` |
| `4e9a3f86` | `37b6ff13d887bbd7b9289d809996a3d13e4f42835f962441169a3d8be467aeeb` |
