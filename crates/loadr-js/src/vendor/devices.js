// Phones and tablets, by user agent: name, width, height and scale. From the list in
// Puppeteer (packages/puppeteer-core/src/common/Device.ts), Copyright 2017 Google Inc.,
// under the Apache License 2.0; see devices.LICENSE. Only its form was changed.
module.exports = {};
for (const [userAgent, devices] of [
  ["Mozilla/5.0 (PlayBook; U; RIM Tablet OS 2.1.0; en-US) AppleWebKit/536.2+ (KHTML like Gecko) Version/7.2.1.0 Safari/536.2+", [
    ["Blackberry PlayBook", 600, 1024, 1],
    ["Blackberry PlayBook landscape", 1024, 600, 1],
  ]],
  ["Mozilla/5.0 (BB10; Touch) AppleWebKit/537.10+ (KHTML, like Gecko) Version/10.0.9.2372 Mobile Safari/537.10+", [
    ["BlackBerry Z30", 360, 640, 2],
    ["BlackBerry Z30 landscape", 640, 360, 2],
  ]],
  ["Mozilla/5.0 (Linux; U; Android 4.3; en-us; SM-N900T Build/JSS15J) AppleWebKit/534.30 (KHTML, like Gecko) Version/4.0 Mobile Safari/534.30", [
    ["Galaxy Note 3", 360, 640, 3],
    ["Galaxy Note 3 landscape", 640, 360, 3],
  ]],
  ["Mozilla/5.0 (Linux; U; Android 4.1; en-us; GT-N7100 Build/JRO03C) AppleWebKit/534.30 (KHTML, like Gecko) Version/4.0 Mobile Safari/534.30", [
    ["Galaxy Note II", 360, 640, 2],
    ["Galaxy Note II landscape", 640, 360, 2],
  ]],
  ["Mozilla/5.0 (Linux; U; Android 4.0; en-us; GT-I9300 Build/IMM76D) AppleWebKit/534.30 (KHTML, like Gecko) Version/4.0 Mobile Safari/534.30", [
    ["Galaxy S III", 360, 640, 2],
    ["Galaxy S III landscape", 640, 360, 2],
  ]],
  ["Mozilla/5.0 (Linux; Android 5.0; SM-G900P Build/LRX21T) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/75.0.3765.0 Mobile Safari/537.36", [
    ["Galaxy S5", 360, 640, 3],
    ["Galaxy S5 landscape", 640, 360, 3],
  ]],
  ["Mozilla/5.0 (Linux; Android 7.0; SM-G950U Build/NRD90M) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/62.0.3202.84 Mobile Safari/537.36", [
    ["Galaxy S8", 360, 740, 3],
    ["Galaxy S8 landscape", 740, 360, 3],
  ]],
  ["Mozilla/5.0 (Linux; Android 8.0.0; SM-G965U Build/R16NW) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/63.0.3239.111 Mobile Safari/537.36", [
    ["Galaxy S9+", 320, 658, 4.5],
    ["Galaxy S9+ landscape", 658, 320, 4.5],
  ]],
  ["Mozilla/5.0 (Linux; Android 8.1.0; SM-T837A) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/70.0.3538.80 Safari/537.36", [
    ["Galaxy Tab S4", 712, 1138, 2.25],
    ["Galaxy Tab S4 landscape", 1138, 712, 2.25],
  ]],
  ["Mozilla/5.0 (iPad; CPU OS 11_0 like Mac OS X) AppleWebKit/604.1.34 (KHTML, like Gecko) Version/11.0 Mobile/15A5341f Safari/604.1", [
    ["iPad", 768, 1024, 2],
    ["iPad landscape", 1024, 768, 2],
    ["iPad Mini", 768, 1024, 2],
    ["iPad Mini landscape", 1024, 768, 2],
    ["iPad Pro", 1024, 1366, 2],
    ["iPad Pro landscape", 1366, 1024, 2],
  ]],
  ["Mozilla/5.0 (iPad; CPU OS 12_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.4 Mobile/15E148 Safari/604.1", [
    ["iPad (gen 6)", 768, 1024, 2],
    ["iPad (gen 6) landscape", 1024, 768, 2],
    ["iPad (gen 7)", 810, 1080, 2],
    ["iPad (gen 7) landscape", 1080, 810, 2],
    ["iPad Pro 11", 834, 1194, 2],
    ["iPad Pro 11 landscape", 1194, 834, 2],
  ]],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 7_1_2 like Mac OS X) AppleWebKit/537.51.2 (KHTML, like Gecko) Version/7.0 Mobile/11D257 Safari/9537.53", [
    ["iPhone 4", 320, 480, 2],
    ["iPhone 4 landscape", 480, 320, 2],
  ]],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 10_3_1 like Mac OS X) AppleWebKit/603.1.30 (KHTML, like Gecko) Version/10.0 Mobile/14E304 Safari/602.1", [
    ["iPhone 5", 320, 568, 2],
    ["iPhone 5 landscape", 568, 320, 2],
    ["iPhone SE", 320, 568, 2],
    ["iPhone SE landscape", 568, 320, 2],
  ]],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 11_0 like Mac OS X) AppleWebKit/604.1.38 (KHTML, like Gecko) Version/11.0 Mobile/15A372 Safari/604.1", [
    ["iPhone 6", 375, 667, 2],
    ["iPhone 6 landscape", 667, 375, 2],
    ["iPhone 6 Plus", 414, 736, 3],
    ["iPhone 6 Plus landscape", 736, 414, 3],
    ["iPhone 7", 375, 667, 2],
    ["iPhone 7 landscape", 667, 375, 2],
    ["iPhone 7 Plus", 414, 736, 3],
    ["iPhone 7 Plus landscape", 736, 414, 3],
    ["iPhone 8", 375, 667, 2],
    ["iPhone 8 landscape", 667, 375, 2],
    ["iPhone 8 Plus", 414, 736, 3],
    ["iPhone 8 Plus landscape", 736, 414, 3],
    ["iPhone X", 375, 812, 3],
    ["iPhone X landscape", 812, 375, 3],
  ]],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 18_5 like Mac OS X) AppleWebKit/603.1.30 (KHTML, like Gecko) Version/26.5 Mobile/19E241 Safari/602.1", [
    ["iPhone SE (3rd gen)", 375, 667, 2],
    ["iPhone SE (3rd gen) landscape", 667, 375, 2],
  ]],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 12_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/12.0 Mobile/15E148 Safari/604.1", [
    ["iPhone XR", 414, 896, 3],
    ["iPhone XR landscape", 896, 414, 3],
  ]],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 13_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/13.1 Mobile/15E148 Safari/604.1", [
    ["iPhone 11", 414, 828, 2],
    ["iPhone 11 landscape", 828, 414, 2],
    ["iPhone 11 Pro", 375, 812, 3],
    ["iPhone 11 Pro landscape", 812, 375, 3],
    ["iPhone 11 Pro Max", 414, 896, 3],
    ["iPhone 11 Pro Max landscape", 896, 414, 3],
  ]],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 14_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.4 Mobile/15E148 Safari/604.1", [
    ["iPhone 12", 390, 844, 3],
    ["iPhone 12 landscape", 844, 390, 3],
    ["iPhone 12 Pro", 390, 844, 3],
    ["iPhone 12 Pro landscape", 844, 390, 3],
    ["iPhone 12 Pro Max", 428, 926, 3],
    ["iPhone 12 Pro Max landscape", 926, 428, 3],
    ["iPhone 12 Mini", 375, 812, 3],
    ["iPhone 12 Mini landscape", 812, 375, 3],
  ]],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 15_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.4 Mobile/15E148 Safari/604.1", [
    ["iPhone 13", 390, 844, 3],
    ["iPhone 13 landscape", 844, 390, 3],
    ["iPhone 13 Pro", 390, 844, 3],
    ["iPhone 13 Pro landscape", 844, 390, 3],
    ["iPhone 13 Pro Max", 428, 926, 3],
    ["iPhone 13 Pro Max landscape", 926, 428, 3],
    ["iPhone 13 Mini", 375, 812, 3],
    ["iPhone 13 Mini landscape", 812, 375, 3],
  ]],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 16_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.6 Mobile/15E148 Safari/604.1", [
    ["iPhone 14", 390, 663, 3],
    ["iPhone 14 landscape", 750, 340, 3],
    ["iPhone 14 Plus", 428, 745, 3],
    ["iPhone 14 Plus landscape", 832, 378, 3],
    ["iPhone 14 Pro", 393, 659, 3],
    ["iPhone 14 Pro landscape", 734, 343, 3],
    ["iPhone 14 Pro Max", 430, 739, 3],
    ["iPhone 14 Pro Max landscape", 814, 380, 3],
  ]],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1", [
    ["iPhone 15", 393, 659, 3],
    ["iPhone 15 landscape", 734, 343, 3],
    ["iPhone 15 Plus", 430, 739, 3],
    ["iPhone 15 Plus landscape", 814, 380, 3],
    ["iPhone 15 Pro", 393, 659, 3],
    ["iPhone 15 Pro landscape", 734, 343, 3],
    ["iPhone 15 Pro Max", 430, 739, 3],
    ["iPhone 15 Pro Max landscape", 814, 380, 3],
  ]],
  ["Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.5 Mobile/15E148 Safari/604.1", [
    ["iPhone 16", 393, 659, 3],
    ["iPhone 16 landscape", 734, 343, 3],
    ["iPhone 16 Plus", 430, 739, 3],
    ["iPhone 16 Plus landscape", 814, 380, 3],
    ["iPhone 16 Pro", 402, 681, 3],
    ["iPhone 16 Pro landscape", 756, 352, 3],
    ["iPhone 16 Pro Max", 440, 763, 3],
    ["iPhone 16 Pro Max landscape", 838, 390, 3],
    ["iPhone 16e", 390, 651, 3],
    ["iPhone 16e landscape", 726, 340, 3],
    ["iPhone 17", 402, 681, 3],
    ["iPhone 17 landscape", 756, 352, 3],
    ["iPhone Air", 420, 719, 3],
    ["iPhone Air landscape", 794, 370, 3],
    ["iPhone 17 Pro", 402, 681, 3],
    ["iPhone 17 Pro landscape", 756, 352, 3],
    ["iPhone 17 Pro Max", 440, 763, 3],
    ["iPhone 17 Pro Max landscape", 838, 390, 3],
    ["iPhone 17e", 390, 651, 3],
    ["iPhone 17e landscape", 726, 340, 3],
  ]],
  ["Mozilla/5.0 (Mobile; LYF/F300B/LYF-F300B-001-01-15-130718-i;Android; rv:48.0) Gecko/48.0 Firefox/48.0 KAIOS/2.5", [
    ["JioPhone 2", 240, 320, 1],
    ["JioPhone 2 landscape", 320, 240, 1],
  ]],
  ["Mozilla/5.0 (Linux; U; en-us; KFAPWI Build/JDQ39) AppleWebKit/535.19 (KHTML, like Gecko) Silk/3.13 Safari/535.19 Silk-Accelerated=true", [
    ["Kindle Fire HDX", 800, 1280, 2],
    ["Kindle Fire HDX landscape", 1280, 800, 2],
  ]],
  ["Mozilla/5.0 (Linux; U; Android 4.4.2; en-us; LGMS323 Build/KOT49I.MS32310c) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/75.0.3765.0 Mobile Safari/537.36", [
    ["LG Optimus L70", 384, 640, 1.25],
    ["LG Optimus L70 landscape", 640, 384, 1.25],
  ]],
  ["Mozilla/5.0 (Windows Phone 10.0; Android 4.2.1; Microsoft; Lumia 550) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/46.0.2486.0 Mobile Safari/537.36 Edge/14.14263", [
    ["Microsoft Lumia 550", 640, 360, 2],
  ]],
  ["Mozilla/5.0 (Windows Phone 10.0; Android 4.2.1; Microsoft; Lumia 950) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/46.0.2486.0 Mobile Safari/537.36 Edge/14.14263", [
    ["Microsoft Lumia 950", 360, 640, 4],
    ["Microsoft Lumia 950 landscape", 640, 360, 4],
  ]],
  ["Mozilla/5.0 (Linux; Android 6.0.1; Nexus 10 Build/MOB31T) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/75.0.3765.0 Safari/537.36", [
    ["Nexus 10", 800, 1280, 2],
    ["Nexus 10 landscape", 1280, 800, 2],
  ]],
  ["Mozilla/5.0 (Linux; Android 4.4.2; Nexus 4 Build/KOT49H) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/75.0.3765.0 Mobile Safari/537.36", [
    ["Nexus 4", 384, 640, 2],
    ["Nexus 4 landscape", 640, 384, 2],
  ]],
  ["Mozilla/5.0 (Linux; Android 6.0; Nexus 5 Build/MRA58N) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/75.0.3765.0 Mobile Safari/537.36", [
    ["Nexus 5", 360, 640, 3],
    ["Nexus 5 landscape", 640, 360, 3],
  ]],
  ["Mozilla/5.0 (Linux; Android 8.0.0; Nexus 5X Build/OPR4.170623.006) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/75.0.3765.0 Mobile Safari/537.36", [
    ["Nexus 5X", 412, 732, 2.625],
    ["Nexus 5X landscape", 732, 412, 2.625],
  ]],
  ["Mozilla/5.0 (Linux; Android 7.1.1; Nexus 6 Build/N6F26U) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/75.0.3765.0 Mobile Safari/537.36", [
    ["Nexus 6", 412, 732, 3.5],
    ["Nexus 6 landscape", 732, 412, 3.5],
  ]],
  ["Mozilla/5.0 (Linux; Android 8.0.0; Nexus 6P Build/OPP3.170518.006) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/75.0.3765.0 Mobile Safari/537.36", [
    ["Nexus 6P", 412, 732, 3.5],
    ["Nexus 6P landscape", 732, 412, 3.5],
  ]],
  ["Mozilla/5.0 (Linux; Android 6.0.1; Nexus 7 Build/MOB30X) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/75.0.3765.0 Safari/537.36", [
    ["Nexus 7", 600, 960, 2],
    ["Nexus 7 landscape", 960, 600, 2],
  ]],
  ["Mozilla/5.0 (compatible; MSIE 10.0; Windows Phone 8.0; Trident/6.0; IEMobile/10.0; ARM; Touch; NOKIA; Lumia 520)", [
    ["Nokia Lumia 520", 320, 533, 1.5],
    ["Nokia Lumia 520 landscape", 533, 320, 1.5],
  ]],
  ["Mozilla/5.0 (MeeGo; NokiaN9) AppleWebKit/534.13 (KHTML, like Gecko) NokiaBrowser/8.5.0 Mobile Safari/534.13", [
    ["Nokia N9", 480, 854, 1],
    ["Nokia N9 landscape", 854, 480, 1],
  ]],
  ["Mozilla/5.0 (Linux; Android 8.0; Pixel 2 Build/OPD3.170816.012) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/75.0.3765.0 Mobile Safari/537.36", [
    ["Pixel 2", 411, 731, 2.625],
    ["Pixel 2 landscape", 731, 411, 2.625],
  ]],
  ["Mozilla/5.0 (Linux; Android 8.0.0; Pixel 2 XL Build/OPD1.170816.004) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/75.0.3765.0 Mobile Safari/537.36", [
    ["Pixel 2 XL", 411, 823, 3.5],
    ["Pixel 2 XL landscape", 823, 411, 3.5],
  ]],
  ["Mozilla/5.0 (Linux; Android 9; Pixel 3 Build/PQ1A.181105.017.A1) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/66.0.3359.158 Mobile Safari/537.36", [
    ["Pixel 3", 393, 786, 2.75],
    ["Pixel 3 landscape", 786, 393, 2.75],
  ]],
  ["Mozilla/5.0 (Linux; Android 10; Pixel 4) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/81.0.4044.138 Mobile Safari/537.36", [
    ["Pixel 4", 353, 745, 3],
    ["Pixel 4 landscape", 745, 353, 3],
  ]],
  ["Mozilla/5.0 (Linux; Android 11; Pixel 4a (5G)) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/99.0.4812.0 Mobile Safari/537.36", [
    ["Pixel 4a (5G)", 353, 745, 3],
    ["Pixel 4a (5G) landscape", 745, 353, 3],
  ]],
  ["Mozilla/5.0 (Linux; Android 11; Pixel 5) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/99.0.4812.0 Mobile Safari/537.36", [
    ["Pixel 5", 393, 851, 3],
    ["Pixel 5 landscape", 851, 393, 3],
  ]],
  ["Mozilla/5.0 (Linux; Android 7.0; Moto G (4)) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/99.0.4812.0 Mobile Safari/537.36", [
    ["Moto G4", 360, 640, 3],
    ["Moto G4 landscape", 640, 360, 3],
  ]],
]) {
  for (const [name, width, height, deviceScaleFactor] of devices) {
    const viewport = { width, height };
    module.exports[name] = { name, userAgent, viewport, deviceScaleFactor, isMobile: true, hasTouch: true };
  }
}
