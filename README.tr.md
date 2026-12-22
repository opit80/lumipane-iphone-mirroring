<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo/logo-dark.svg">
    <img src="docs/assets/logo/logo-light.svg" alt="Lumipane" width="340">
  </picture>
</p>

<h1 align="center">Windows'ta iPhone ekranını yansıt ve kontrol et</h1>

<p align="center">
  Lumipane, iPhone veya iPad'ini sesiyle birlikte Windows bilgisayarında bir pencerede gösterir.<br>
  USB ya da Wi-Fi üzerinden fare ve klavyenle kullanırsın.<br>
  Betikler ve yapay zekâ ajanları da onu terminalden yönetebilir.
</p>

<p align="center"><a href="README.md">English</a> · <b>Türkçe</b></p>

<p align="center">
  <img alt="Windows 10 ve 11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-A3274B?style=flat-square&labelColor=17151F">
  <img alt="iOS ve iPadOS 27 veya üstü" src="https://img.shields.io/badge/iOS%20%7C%20iPadOS-27%2B-A3274B?style=flat-square&labelColor=17151F">
  <img alt="USB veya Wi-Fi ile bağlanır" src="https://img.shields.io/badge/ba%C4%9Flant%C4%B1-USB%20%7C%20Wi--Fi-A3274B?style=flat-square&labelColor=17151F">
  <img alt="Ses bilgisayarda çalar" src="https://img.shields.io/badge/ses-bilgisayarda-A3274B?style=flat-square&labelColor=17151F">
  <img alt="JSON çıktılı terminal komutları" src="https://img.shields.io/badge/terminal-----json-A3274B?style=flat-square&labelColor=17151F">
  <img alt="Jailbreak gerekmez" src="https://img.shields.io/badge/jailbreak-gerekmez-A3274B?style=flat-square&labelColor=17151F">
  <img alt="Rust ile yazıldı" src="https://img.shields.io/badge/dil-Rust-A3274B?style=flat-square&labelColor=17151F">
  <a href="LICENSE"><img alt="MIT lisansı" src="https://img.shields.io/badge/lisans-MIT-A3274B?style=flat-square&labelColor=17151F"></a>
</p>

<p align="center">
  <img src="docs/assets/demo.gif" alt="Windows'ta Lumipane penceresi: terminal komutları iPhone'un Hesap Makinesi'nde 12 × 34 = 408 işlemini yapıyor, yanında yapay zekâ ajanları rehberi" width="620">
</p>

<p align="center">
  <img src="docs/assets/state-live.png" alt="iPhone ekranı, canlı" width="23%">
  <img src="docs/assets/state-tap.png" alt="iPhone'da basılı tutulan bir tuş" width="23%">
  <img src="docs/assets/state-recording.png" alt="Kayıt sırasında çubuk" width="23%">
  <img src="docs/assets/state-agents.png" alt="Rehber, iPhone'un yapay zekâ ajanlarına hazır olduğunu söylüyor" width="23%">
</p>
<p align="center"><sub>iPhone 17 Pro ile Wi-Fi üzerinden gerçek görüntüler: <b>canlı</b> · <b>dokunma</b> · <b>kayıt</b> · <b>ajanlara hazır</b></sub></p>

Mac, jailbreak ya da hesap gerekmez; telefona uygulama kurulmaz.

**[Başla](#başla)** · [Terminal](#terminalden-kullanım) · [Gizlilik](#gizlilik) · [Rehberler](#rehberler)

## Neler yapar?

- **Gör ve duy.** Ekran ve ses bilgisayarında; pencere, kendi iPhone modelin gibi
  çizilir.
- **Kontrol et.** Dokunmak için tıkla, kaydırmak için sürükle, klavyenle yaz.
  <kbd>Ctrl</kbd>, ⌘ gibi çalışır.
- **Kablosuz kullan.** Bir kez kabloyla bağla, sonra çıkar: Wi-Fi üzerinden sürer.
- **Paylaş.** Pano ortaktır; dosyalar iki yönde sürükleyip bırakılır.
- **Kaydet.** Küçük bir düzenleyiciyle ekran görüntüsü al, sesli video kaydet.
- **Masanı genişlet.** iPad, bilgisayarın ikinci ekranı olabilir.

Uygulamanın arayüzü şimdilik yalnız İngilizce.

## Başla

Gerekenler:

- Windows 11 ya da Windows 10 (1809 veya üstü) yüklü 64 bit bilgisayar
- **iOS / iPadOS 27 veya üstü** ve parolası olan bir iPhone ya da iPad
- USB sürücüsü için Microsoft Store'dan ücretsiz
  [Apple Devices](https://apps.microsoft.com/detail/9np83lwlpz9k)
- ilk bağlantı için kablo

**1. Kur.** [Son sürümden](https://github.com/opit80/lumipane-iphone-mirroring/releases/latest)
**Lumipane-Setup** dosyasını indirip çalıştır; yönetici izni gerekmez. Oradaki
**portable** zip ise kurulum istemez, her klasörden çalışır. Lumipane kod imzalı
olmadığı için Windows ilk açılışta uyarabilir: *Ek bilgi › Yine de çalıştır*'ı seç.

**2. Bağlan.** iPhone'u tak, kilidini aç ve **Güven**'e dokun. Ardından
*Ayarlar › Gizlilik ve Güvenlik › Geliştirici Modu*'nu aç. Lumipane'in karşılama
ekranı biten adımları işaretler.

Takıldın mı? [Başlangıç](docs/wiki/Getting-Started.md) ve
[Sorun giderme](docs/wiki/Troubleshooting.md) sayfalarına bak (İngilizce). Kendin derlemek istersen:
[Kaynaktan derleme](docs/wiki/Building-from-Source.md).

## Terminalden kullanım

Pencere açıkken `Lumipane.exe` komut da alır. Komutlar telefondaki her uygulamada
çalışır:

```powershell
cd "$env:LOCALAPPDATA\Programs\Lumipane"   # ya da portable klasörü
.\Lumipane.exe screenshot shot.png
.\Lumipane.exe tap 200 430
.\Lumipane.exe type "bilgisayardan merhaba"
```

Safari'de sayfayı okuyup öğelerine dokunabilir. Yani siteni Windows'tan, gerçek iOS
Safari'sinde deneyebilirsin:

```powershell
# geliştirme sunucusu yalnız localhost'u değil, ağdan gelen bağlantıları da kabul etmeli
.\Lumipane.exe open http://localhost:3000
.\Lumipane.exe snapshot -i   # düğmeler, bağlantılar ve alanlar: @e1, @e2...
.\Lumipane.exe click @e3
.\Lumipane.exe logs          # sayfanın konsolu
```

Ajanların okuyabileceği çıktı için `--json` ekle. Safari komutları için Web
Denetçisi açık olmalı; nasıl açılacağını `setup` komutu gösterir. Gerisi
[Terminal ve yapay zekâ ajanları](docs/wiki/Terminal-and-AI-Agents.md) sayfasında.

## Gizlilik

Ekranın, girdilerin, dosyaların ve panon yalnız bilgisayarınla iPhone'un arasında
gider. Sunucu ve telemetri yok.

Lumipane iki iş için internete çıkar. Telefonda Apple'ın geliştirici hizmetlerini
kurarken Apple'ın disk görüntüsünü GitHub'dan indirir ve Apple'dan onay ister; bu
istekte telefonun çip kimlikleri gönderilir. Günde bir kez de GitHub'a yeni sürüm
var mı diye sorar; sana sormadan hiçbir şey kurmaz.
[Ne gönderilir, nasıl kapatılır](docs/wiki/Privacy-and-Security.md)

## Bilmen gerekenler

- Lumipane kod imzalı değil; Windows'un Akıllı Uygulama Denetimi onu
  [engelleyebilir](docs/wiki/Troubleshooting.md#connecting).
- Aynı anda tek cihaz yansıtılır.
- iPad ikinci ekranken dokunmayla değil, bilgisayarın fare ve klavyesiyle
  kullanılır; görüntüsü ağında şifrelenmez.
- Windows 11'de iPhone 17 Pro ile denendi. Temel aldığı Mirrorly ise iPhone 11 ve
  iPad (10. nesil) ile denenmişti.
- [Linux sürümü](docs/wiki/Linux.md) deneysel; son değişikliklerden sonra yeniden
  derlenip denenmedi.

## Rehberler

Rehberler İngilizcedir.

**Kullanım:**
[Fare, klavye ve panel](docs/wiki/Using-Lumipane.md) ·
[Dosyalar ve pano](docs/wiki/Files-and-Clipboard.md) ·
[Ekran görüntüsü ve kayıt](docs/wiki/Screenshots-and-Recordings.md) ·
[İkinci ekran olarak iPad](docs/wiki/iPad-as-a-Display.md) ·
[USB ve Wi-Fi](docs/wiki/USB-and-Wi-Fi.md) ·
[Sık sorulanlar](docs/wiki/FAQ.md)

**Geliştirme:**
[Kaynaktan derleme](docs/wiki/Building-from-Source.md) ·
[Mimari](docs/wiki/Architecture.md) ·
[Gecikme](docs/LATENCY.md) ·
[Fizibilite](docs/FEASIBILITY.md) ·
[Sürümler ve CI](docs/wiki/Releases-and-CI.md)

Bir sorun mu var? [Bildir](../../issues).

## Emeği geçenler ve lisans

Lumipane, AnasSAV'ın [Mirrorly](https://github.com/AnasSAV/mirrorly) 2.0.2
sürümünden doğdu: bağlantı, görüntü ve girdi çekirdeği oradan gelir. Ayrı
geliştirildiği için sorunlarını lütfen buraya bildir. Ayrıca
[idevice](https://github.com/jkcoxson/idevice),
[pymobiledevice3](https://github.com/doronz88/pymobiledevice3),
[FFmpeg](https://ffmpeg.org) ve
[Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)
üzerine kuruludur.

[MIT lisansı](LICENSE). FFmpeg LGPL v3, Virtual Display Driver ise MIT lisansıyla
kullanılır.

<sub>Apple Inc. ile bağlantılı değildir ve onun tarafından onaylanmamıştır. iPhone,
iPad, iOS, Safari, Mac ve Xcode, Apple Inc.'in ticari markalarıdır.</sub>
