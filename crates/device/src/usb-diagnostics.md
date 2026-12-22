# USB tanı

`MIRROR_USB_EXTRAS` her bağlantı girişiminde okunur. Ortam değişkeni yoksa
`all`; `none` bütün tanı ekstralarını kapatır. Virgülle ayrılan adlar:
`orientation,clipboard,panel,battery,apps,audio_route,wifi_pair`.
Büyük/küçük harf ve çevre boşlukları önemsenmez. Hatalı veya boş değer
uyarıyla `none` olur; `all`/`none` başka adlarla birleştirilemez.
Wi-Fi oturumları bu anahtardan etkilenmez.

`panel` USB envanteri/Wi-Fi erişilebilirlik yoklamasını,
`battery` pil sorgusunu bağımsız açar. Parlaklık komutları HID yolunu kullanır.
`apps` uygulama listesi/ikonlarının
yanında cihaz API işçisini açar; kapalıyken doğrudan ekran görüntüsü ve
uygulama başlatma API'leri de kullanılamaz. `wifi_pair` mevcut Wi-Fi kaydını
USB üzerinden doğrular; kayıt yoksa veya kimlik gönderildikten sonra açık bir
kimlik doğrulama/bilinmeyen eş reddi gelirse yeniden eşleştirir.
Geçici bağlantı hatasında mevcut kaydı korur. Bu işlem `--no-wifi` veya
`wifi_pair` ekstrası kapalıysa çalışmaz.

Wi-Fi pair-verify sırasında yalnız kimlik gönderildikten sonraki açık kimlik
doğrulama/bilinmeyen eş reddi, o kaydın kimliği ve açık anahtarı için süreç
boyunca engellenir. İlk aşamadaki retler, BACKOFF ve belirsiz protokol hataları
30–300 saniyelik üstel beklemeden sonra USB olmadan yeniden denenir; telefonun
TLV bekleme süresi daha uzunsa ona uyulur. Ağ kopması/zaman aşımı kaydı
engellemez. USB takılması beklemeyi keser; zorunlu Wi-Fi seçimi kurtarma
denemesinde USB yoluna izin verir (Windows ve Linux). 30 saniyede bir
diğer/yeni kayıtlar tekrar aranır. Uygulama
yeniden açıldığında Wi-Fi kaydı bir kez daha denenebilir; USB ile açıldığında
mevcut kayıt da doğrulanır. Kayıt dosyaları bu hata nedeniyle silinmez; yeni
kayıt aynı dizindeki geçici dosyaya tam yazılıp diske aktarıldıktan sonra
atomik değiştirilir. Yazma/değiştirme hatasında eski kayıt korunur.
`audio_route` kapalıyken ortam/UI ses deneyi seçimi yok sayılır: upstream
`Both` uç bilgileri, özellik maskesi 140, ses modu 6 ve video modu 5 kullanılır.
Upstream'deki telefon keşif işçisinin 2 saniyelik `ListDevices` yoklaması sürer.

## İnceleme sonucu

En güçlü zamanlama adayı panelin ilk pil sorgusudur: `session/panel.rs::poll`
ilk turda (`round=0`) önce 2 saniyeye kadar Wi-Fi keşfi, ardından 1 saniyeye
kadar TCP kontrolü bekleyebilir; sonra `read_battery` yeni lockdown oturumu
açar. Bu yol medya sonrası 2–3 saniyelik düşüşle uyumludur. Yön servisi de
başlangıçta lockdown açar ve 750 ms aralıklarla aynı SpringBoard bağlantısını
kullanır. Henüz hangi isteğin telefonun usbmuxd kaydını düşürdüğü kanıtlanmadı.
Verilen log'da ilk lockdown ve medya kurulumu başarılı olduğundan, o oturumda
yanlış HostID'nin reddedildiğine dair kanıt da yoktur; kayıt düzeltmesi bu
belirsizliği giderir, kopmanın nedenini tek başına kanıtlamaz.

Somut kayıt seçimi hatası düzeltildi: `conn.rs::get_pairing_file` eskiden
Lumipane'nin özel kaydını Apple'ın güncel kaydından önce seçiyordu. Artık
önce usbmuxd `ReadPairRecord` kullanılır; Apple'ın plist dosyası doğrudan
okunmaz. Özel kayıt yalnız Apple kaydı reddedildikten sonra setup sırasında
doğrulanır; başarılı fallback aynı oturumun servisleri/pil yolu arasında
paylaşılır. Sonraki bağlantı yeniden Apple kaydını dener. Trust onarımı
sonucunda Apple `SavePairRecord` kabul etmezse yeni kayıt oturuma aktarılır.
Pil yolu artık mevcut USB provider'ını paylaşır ve `StopSession` gönderir.

Panel `Listen` kullanmıyor; her envanter turu ayrı, kısa ömürlü `ListDevices`
bağlantısıdır. Uygulama/ikon servis istemcileri istek sonunda düşer; yön
istemcisi watcher/session sona erince düşer. idevice 0.1.68'in varsayılan
servis bağlantısı geçici lockdown soketini düşürür; açık `StopSession`
göndermez. Aynı davranış upstream CoreDeviceProxy yolunda da var.
Varsayılan `Both` ses parametreleri de upstream ile aynı. Bu gözlemler tek
başına telefonun usbmuxd'den tamamen kaybolmasını açıklamaz.

## iPhone ile sıralı deneme

1. Tanı değişikliklerini içeren exe'yi aynı PowerShell oturumundan başlatın:
   `$env:MIRROR_USB_EXTRAS='none'`, ardından `Lumipane.exe --console`.
   Ortam değişikliği açık uygulamaya aktarılmaz; her denemede yeniden başlatın.
   Kabloyu çıkarıp takın, USB'yi seçin, 60 saniye görüntü/HID/sesi deneyin.
2. `none` kararlıysa önce
   `$env:MIRROR_USB_EXTRAS='orientation,clipboard,panel,battery'`, ardından
   `$env:MIRROR_USB_EXTRAS='apps,audio_route,wifi_pair'` deneyin.
   Her denemede kabloyu çıkarıp takarak usbmuxd cihazını geri getirin.
3. Düşüren grubu yarıya bölün; özellikle `battery`, `panel` ve
   `panel,battery` değerlerini ayrı deneyin. `battery` tek başınayken panelin
   Wi-Fi keşif beklemesi yoktur; başlangıç zamanı bu nedenle erkene kayabilir.
   İki yarı ayrı ayrı kararlıysa birlikte etkinleştirip etkileşimi sınayın.
4. `none` da düşerse ekstralar yeterli açıklama değildir. `all` kararlıysa
   kayıt seçimi/pil oturumu düzeltmesi etkili olmuş olabilir. Her sonucu
   birkaç kez tekrar edin. Wi-Fi eşleşme kaydını sırf bu test için silmeyin;
   `usb extra started name=wifi_pair` yoksa eşleştirme yeniden çalışmamıştır.
5. Normal davranışa dönüş: `Remove-Item Env:MIRROR_USB_EXTRAS` ve yeniden
   başlatma (veya değeri `all` yapma).

`%LOCALAPPDATA%\Lumipane\logs` veya `--console` çıktısında:

- `USB extras policy enabled=[]`: `none` doğrulaması; bu USB oturumunda
  hiçbir `usb extra started` satırı olmamalı.
- `usb extra started name=...`: gerçekten etkinleştirilen işçi/yol;
  `battery` satırı ilk pil isteğinin hemen öncesindedir.
- `USB pairing record selected source=...`: `usbmuxd ReadPairRecord` veya
  açıkça seçilmiş `Lumipane fallback`. Kimlik/sertifika içerikleri yazılmaz.
- `USB battery query started/finished`: başarı ve timeout; düşüşü bu zamanla
  karşılaştırın. `device API request` ve `device service connect via usbmuxd
  lockdown` satırları uygulama/yön çağrılarını ayırır.
- `media stream up`, `video tunnel transport failed`, `video tunnel
  unexpectedly closed`: UTC zamanlarını dış PnP/ListDevices izlemesiyle
  karşılaştırın (verilen örnekte yerel saat UTC+3).

Donanım sonucu bu çalışma ortamından doğrulanamaz; TLS kapanma hatası kök
nedenin kendisini değil, taşıma bağlantısının kapanmasını gösterir.
