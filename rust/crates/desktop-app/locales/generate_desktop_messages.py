#!/usr/bin/env python3
"""Generate desktop_messages.json, the translations the Rust Desktop embeds.

The locale files of the Desktop screens (rust/apps/desktop/frontend/src/locales) are the
one source. A translation whose English changed since is left out, so the app shows the
English for it: the first 12 hex digits of the SHA-256 of the English text must equal the
stored source hash (rust/apps/desktop/i18n/source-hashes), the same rule
the screens use. Two sets of texts that only Rust uses are added: the 15
Desktop 4.0 settings keys and the texts in RUST_ONLY.

Run it after every change to a locale file. tests/test_desktop_screens.py runs --check.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

LOCALES: list[str] = [
    "en",
    "es",
    "pt-BR",
    "fr",
    "de",
    "it",
    "nl",
    "pl",
    "ru",
    "uk",
    "tr",
    "ar",
    "hi",
    "id",
    "vi",
    "th",
    "fil",
    "zh-Hans",
    "ja",
    "ko",
]

# 15 Desktop 4.0 settings keys the screens' locale files do not have.
OVERLAY_4_0: dict[str, dict[str, str]] = {
    "en": {
        "go.app.settings.earnerSecrets.help": "How earner credentials are delivered to containers (file or env).",
        "go.app.settings.earnerSecrets.label": "Earner secrets delivery",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Optional override key for the EarnFM balance collector.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "EarnFM collector key",
        "go.app.settings.isolation.help": "Keep earners off the local network (auto, on, or off).",
        "go.app.settings.pidsLimit.help": "Maximum process count per earner container.",
        "go.app.settings.pidsLimit.label": "Container process limit",
        "go.app.settings.proxiedOnly.help": "Refuse to start earners on this computer's direct IP.",
        "go.app.settings.proxiedOnly.label": "Only proxied earners",
        "go.app.settings.proxiedOnly.locked": "{var} is set for this app, so this stays on. Remove it and start the app again to change it here.",
        "go.app.notify.holdDirect.message": "Could not finish changing: {names}. Until that is done, these may start from this computer's own IP. This is tried again by itself. Check that Docker is running.",
        "go.app.settings.repocketFirebaseKey.help": "Optional override key for the Repocket balance collector.",
        "go.app.settings.repocketFirebaseKey.label": "Repocket collector key",
        "go.app.settings.tunnelImage.help": "Override container image for proxy tunnel sidecars.",
        "go.app.settings.tunnelImage.label": "Proxy tunnel image",
    },
    "es": {
        "go.app.settings.earnerSecrets.help": "Cómo se entregan las credenciales a los contenedores (file o env).",
        "go.app.settings.earnerSecrets.label": "Entrega de credenciales a contenedores",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Clave opcional para el recolector de saldo de EarnFM.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "Clave del recolector de EarnFM",
        "go.app.settings.isolation.help": "Mantén los servicios aislados de la red local (auto, on u off).",
        "go.app.settings.pidsLimit.help": "Número máximo de procesos por contenedor.",
        "go.app.settings.pidsLimit.label": "Límite de procesos del contenedor",
        "go.app.settings.proxiedOnly.help": "Impide iniciar servicios usando la IP directa de este equipo.",
        "go.app.settings.proxiedOnly.label": "Solo servicios con proxy",
        "go.app.settings.proxiedOnly.locked": "{var} está definida para esta aplicación, así que esto sigue activado. Quítala y vuelve a iniciar la aplicación para cambiarlo aquí.",
        "go.app.notify.holdDirect.message": "No se pudo terminar de cambiar: {names}. Hasta entonces, estos pueden iniciarse desde la IP propia de este ordenador. Se vuelve a intentar automáticamente. Comprueba que Docker esté en marcha.",
        "go.app.settings.repocketFirebaseKey.help": "Clave opcional para el recolector de saldo de Repocket.",
        "go.app.settings.repocketFirebaseKey.label": "Clave del recolector de Repocket",
        "go.app.settings.tunnelImage.help": "Imagen de contenedor alternativa para los túneles proxy.",
        "go.app.settings.tunnelImage.label": "Imagen del túnel proxy",
    },
    "pt-BR": {
        "go.app.settings.earnerSecrets.help": "Como as credenciais são entregues aos contêineres (file ou env).",
        "go.app.settings.earnerSecrets.label": "Entrega de credenciais aos contêineres",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Chave opcional para o coletor de saldo do EarnFM.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "Chave do coletor EarnFM",
        "go.app.settings.isolation.help": "Mantém os serviços isolados da rede local (auto, on ou off).",
        "go.app.settings.pidsLimit.help": "Número máximo de processos por contêiner.",
        "go.app.settings.pidsLimit.label": "Limite de processos do contêiner",
        "go.app.settings.proxiedOnly.help": "Impede iniciar serviços no IP direto deste computador.",
        "go.app.settings.proxiedOnly.label": "Somente serviços via proxy",
        "go.app.settings.proxiedOnly.locked": "{var} está definida para este aplicativo, então isto continua ativado. Remova-a e reinicie o aplicativo para mudar aqui.",
        "go.app.notify.holdDirect.message": "Não foi possível concluir a alteração de: {names}. Até lá, eles podem iniciar com o IP próprio deste computador. Uma nova tentativa é feita automaticamente. Verifique se o Docker está em execução.",
        "go.app.settings.repocketFirebaseKey.help": "Chave opcional para o coletor de saldo do Repocket.",
        "go.app.settings.repocketFirebaseKey.label": "Chave do coletor Repocket",
        "go.app.settings.tunnelImage.help": "Substitui a imagem de contêiner dos túneis proxy.",
        "go.app.settings.tunnelImage.label": "Imagem do túnel proxy",
    },
    "fr": {
        "go.app.settings.earnerSecrets.help": "Méthode de transmission des identifiants aux conteneurs (file ou env).",
        "go.app.settings.earnerSecrets.label": "Transmission des identifiants",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Clé facultative pour le collecteur de solde EarnFM.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "Clé du collecteur EarnFM",
        "go.app.settings.isolation.help": "Garde les services à l'écart du réseau local (auto, on ou off).",
        "go.app.settings.pidsLimit.help": "Nombre maximal de processus par conteneur.",
        "go.app.settings.pidsLimit.label": "Limite de processus par conteneur",
        "go.app.settings.proxiedOnly.help": "Refuse de démarrer des services sur l'IP directe de cet ordinateur.",
        "go.app.settings.proxiedOnly.label": "Services via proxy uniquement",
        "go.app.settings.proxiedOnly.locked": "{var} est définie pour cette application, donc ce réglage reste activé. Retirez-la et relancez l'application pour le modifier ici.",
        "go.app.notify.holdDirect.message": "Impossible de terminer la modification de : {names}. En attendant, ceux-ci peuvent démarrer depuis l'IP propre de cet ordinateur. Une nouvelle tentative a lieu automatiquement. Vérifiez que Docker est lancé.",
        "go.app.settings.repocketFirebaseKey.help": "Clé facultative pour le collecteur de solde Repocket.",
        "go.app.settings.repocketFirebaseKey.label": "Clé du collecteur Repocket",
        "go.app.settings.tunnelImage.help": "Image de conteneur personnalisée pour les tunnels proxy.",
        "go.app.settings.tunnelImage.label": "Image du tunnel proxy",
    },
    "de": {
        "go.app.settings.earnerSecrets.help": "Wie Zugangsdaten an Container übergeben werden (file oder env).",
        "go.app.settings.earnerSecrets.label": "Übergabe der Zugangsdaten",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Optionaler Schlüssel für den EarnFM-Guthaben-Collector.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "EarnFM-Collector-Schlüssel",
        "go.app.settings.isolation.help": "Hält Dienste vom lokalen Netzwerk fern (auto, on oder off).",
        "go.app.settings.pidsLimit.help": "Maximale Anzahl an Prozessen pro Container.",
        "go.app.settings.pidsLimit.label": "Prozesslimit pro Container",
        "go.app.settings.proxiedOnly.help": "Verweigert den Start von Diensten über die direkte IP dieses Computers.",
        "go.app.settings.proxiedOnly.label": "Nur Dienste über Proxy",
        "go.app.settings.proxiedOnly.locked": "{var} ist für diese App gesetzt, deshalb bleibt dies eingeschaltet. Entfernen Sie die Variable und starten Sie die App neu, um es hier zu ändern.",
        "go.app.notify.holdDirect.message": "Die Änderung konnte nicht abgeschlossen werden: {names}. Bis dahin können diese über die eigene IP dieses Computers starten. Es wird automatisch erneut versucht. Prüfen Sie, ob Docker läuft.",
        "go.app.settings.repocketFirebaseKey.help": "Optionaler Schlüssel für den Repocket-Guthaben-Collector.",
        "go.app.settings.repocketFirebaseKey.label": "Repocket-Collector-Schlüssel",
        "go.app.settings.tunnelImage.help": "Container-Image für Proxy-Tunnel-Sidecars überschreiben.",
        "go.app.settings.tunnelImage.label": "Proxy-Tunnel-Image",
    },
    "it": {
        "go.app.settings.earnerSecrets.help": "Come le credenziali vengono passate ai container (file o env).",
        "go.app.settings.earnerSecrets.label": "Consegna credenziali ai container",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Chiave facoltativa per il collector del saldo EarnFM.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "Chiave collector EarnFM",
        "go.app.settings.isolation.help": "Mantiene i servizi isolati dalla rete locale (auto, on o off).",
        "go.app.settings.pidsLimit.help": "Numero massimo di processi per container.",
        "go.app.settings.pidsLimit.label": "Limite processi del container",
        "go.app.settings.proxiedOnly.help": "Rifiuta di avviare servizi sull'IP diretto di questo computer.",
        "go.app.settings.proxiedOnly.label": "Solo servizi tramite proxy",
        "go.app.settings.proxiedOnly.locked": "{var} è impostata per questa app, quindi questa opzione resta attiva. Rimuovila e riavvia l'app per cambiarla qui.",
        "go.app.notify.holdDirect.message": "Impossibile completare la modifica di: {names}. Fino ad allora, questi possono avviarsi dall'IP di questo computer. Il tentativo viene ripetuto automaticamente. Verifica che Docker sia in esecuzione.",
        "go.app.settings.repocketFirebaseKey.help": "Chiave facoltativa per il collector del saldo Repocket.",
        "go.app.settings.repocketFirebaseKey.label": "Chiave collector Repocket",
        "go.app.settings.tunnelImage.help": "Immagine container personalizzata per i sidecar del tunnel proxy.",
        "go.app.settings.tunnelImage.label": "Immagine tunnel proxy",
    },
    "nl": {
        "go.app.settings.earnerSecrets.help": "Hoe inloggegevens aan containers worden doorgegeven (file of env).",
        "go.app.settings.earnerSecrets.label": "Levering van inloggegevens",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Optionele sleutel voor de EarnFM-saldocollector.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "EarnFM-collectorsleutel",
        "go.app.settings.isolation.help": "Houdt services weg van het lokale netwerk (auto, on of off).",
        "go.app.settings.pidsLimit.help": "Maximaal aantal processen per container.",
        "go.app.settings.pidsLimit.label": "Proceslimiet per container",
        "go.app.settings.proxiedOnly.help": "Weigert services te starten op het directe IP-adres van deze computer.",
        "go.app.settings.proxiedOnly.label": "Alleen services via proxy",
        "go.app.settings.proxiedOnly.locked": "{var} is ingesteld voor deze app, dus dit blijft aan. Verwijder de variabele en start de app opnieuw om dit hier te wijzigen.",
        "go.app.notify.holdDirect.message": "Kon de wijziging niet afronden: {names}. Tot dat klaar is, kunnen deze vanaf het eigen IP van deze computer starten. Dit wordt vanzelf opnieuw geprobeerd. Controleer of Docker actief is.",
        "go.app.settings.repocketFirebaseKey.help": "Optionele sleutel voor de Repocket-saldocollector.",
        "go.app.settings.repocketFirebaseKey.label": "Repocket-collectorsleutel",
        "go.app.settings.tunnelImage.help": "Aangepaste containerimage voor proxy-tunnel-sidecars.",
        "go.app.settings.tunnelImage.label": "Proxy-tunnelimage",
    },
    "pl": {
        "go.app.settings.earnerSecrets.help": "Sposób przekazywania danych uwierzytelniających do kontenerów (file lub env).",
        "go.app.settings.earnerSecrets.label": "Przekazywanie danych uwierzytelniających",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Opcjonalny klucz dla kolektora salda EarnFM.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "Klucz kolektora EarnFM",
        "go.app.settings.isolation.help": "Izoluje usługi od sieci lokalnej (auto, on lub off).",
        "go.app.settings.pidsLimit.help": "Maksymalna liczba procesów w jednym kontenerze.",
        "go.app.settings.pidsLimit.label": "Limit procesów w kontenerze",
        "go.app.settings.proxiedOnly.help": "Odrzuca uruchamianie usług na bezpośrednim adresie IP tego komputera.",
        "go.app.settings.proxiedOnly.label": "Tylko usługi przez proxy",
        "go.app.settings.proxiedOnly.locked": "Zmienna {var} jest ustawiona dla tej aplikacji, więc ta opcja pozostaje włączona. Usuń ją i uruchom aplikację ponownie, aby zmienić to tutaj.",
        "go.app.notify.holdDirect.message": "Nie udało się dokończyć zmiany: {names}. Do tego czasu mogą one wystartować z własnego adresu IP tego komputera. Próba zostanie ponowiona automatycznie. Sprawdź, czy Docker działa.",
        "go.app.settings.repocketFirebaseKey.help": "Opcjonalny klucz dla kolektora salda Repocket.",
        "go.app.settings.repocketFirebaseKey.label": "Klucz kolektora Repocket",
        "go.app.settings.tunnelImage.help": "Niestandardowy obraz kontenera dla kontenerów pomocniczych tunelu proxy.",
        "go.app.settings.tunnelImage.label": "Obraz tunelu proxy",
    },
    "ru": {
        "go.app.settings.earnerSecrets.help": "Способ передачи учётных данных в контейнеры (file или env).",
        "go.app.settings.earnerSecrets.label": "Передача учётных данных",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Необязательный ключ для сборщика баланса EarnFM.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "Ключ сборщика EarnFM",
        "go.app.settings.isolation.help": "Изолирует сервисы от локальной сети (auto, on или off).",
        "go.app.settings.pidsLimit.help": "Максимальное количество процессов в контейнере.",
        "go.app.settings.pidsLimit.label": "Лимит процессов в контейнере",
        "go.app.settings.proxiedOnly.help": "Запрещает запуск сервисов через прямой IP этого компьютера.",
        "go.app.settings.proxiedOnly.label": "Только сервисы через прокси",
        "go.app.settings.proxiedOnly.locked": "Для этого приложения задана переменная {var}, поэтому параметр остаётся включённым. Удалите её и перезапустите приложение, чтобы изменить его здесь.",
        "go.app.notify.holdDirect.message": "Не удалось завершить изменение: {names}. До этого момента они могут запуститься с собственного IP этого компьютера. Попытка повторится автоматически. Проверьте, что Docker запущен.",
        "go.app.settings.repocketFirebaseKey.help": "Необязательный ключ для сборщика баланса Repocket.",
        "go.app.settings.repocketFirebaseKey.label": "Ключ сборщика Repocket",
        "go.app.settings.tunnelImage.help": "Переопределение образа контейнера для прокси-туннелей.",
        "go.app.settings.tunnelImage.label": "Образ прокси-туннеля",
    },
    "uk": {
        "go.app.settings.earnerSecrets.help": "Спосіб передачі облікових даних у контейнери (file або env).",
        "go.app.settings.earnerSecrets.label": "Передача облікових даних",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Необов'язковий ключ для збирача балансу EarnFM.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "Ключ збирача EarnFM",
        "go.app.settings.isolation.help": "Ізолює сервіси від локальної мережі (auto, on або off).",
        "go.app.settings.pidsLimit.help": "Максимальна кількість процесів у контейнері.",
        "go.app.settings.pidsLimit.label": "Ліміт процесів у контейнері",
        "go.app.settings.proxiedOnly.help": "Забороняє запуск сервісів через пряму IP-адресу цього комп'ютера.",
        "go.app.settings.proxiedOnly.label": "Лише сервіси через проксі",
        "go.app.settings.proxiedOnly.locked": "Для цього застосунку задано змінну {var}, тому параметр залишається увімкненим. Видаліть її та перезапустіть застосунок, щоб змінити його тут.",
        "go.app.notify.holdDirect.message": "Не вдалося завершити зміну: {names}. До того часу вони можуть запуститися з власної IP-адреси цього комп'ютера. Спроба повториться автоматично. Перевірте, чи запущено Docker.",
        "go.app.settings.repocketFirebaseKey.help": "Необов'язковий ключ для збирача балансу Repocket.",
        "go.app.settings.repocketFirebaseKey.label": "Ключ збирача Repocket",
        "go.app.settings.tunnelImage.help": "Перевизначення образу контейнера для проксі-тунелів.",
        "go.app.settings.tunnelImage.label": "Образ проксі-тунелю",
    },
    "tr": {
        "go.app.settings.earnerSecrets.help": "Kimlik bilgilerinin konteynerlere nasıl iletileceği (file veya env).",
        "go.app.settings.earnerSecrets.label": "Kimlik bilgisi iletimi",
        "go.app.settings.earnfmSupabaseAnonKey.help": "EarnFM bakiye toplayıcısı için isteğe bağlı anahtar.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "EarnFM toplayıcı anahtarı",
        "go.app.settings.isolation.help": "Hizmetleri yerel ağdan uzak tutar (auto, on veya off).",
        "go.app.settings.pidsLimit.help": "Konteyner başına en fazla işlem sayısı.",
        "go.app.settings.pidsLimit.label": "Konteyner işlem sınırı",
        "go.app.settings.proxiedOnly.help": "Hizmetlerin bu bilgisayarın doğrudan IP adresiyle başlamasını engeller.",
        "go.app.settings.proxiedOnly.label": "Yalnızca proxy kullanan hizmetler",
        "go.app.settings.proxiedOnly.locked": "{var} bu uygulama için ayarlı, bu yüzden bu seçenek açık kalır. Burada değiştirmek için değişkeni kaldırıp uygulamayı yeniden başlatın.",
        "go.app.notify.holdDirect.message": "Değişiklik tamamlanamadı: {names}. Tamamlanana kadar bunlar bu bilgisayarın kendi IP adresinden başlayabilir. Otomatik olarak yeniden denenir. Docker'ın çalıştığını kontrol edin.",
        "go.app.settings.repocketFirebaseKey.help": "Repocket bakiye toplayıcısı için isteğe bağlı anahtar.",
        "go.app.settings.repocketFirebaseKey.label": "Repocket toplayıcı anahtarı",
        "go.app.settings.tunnelImage.help": "Proxy tünel yardımcı konteynerleri için özel görüntü.",
        "go.app.settings.tunnelImage.label": "Proxy tünel görüntüsü",
    },
    "ar": {
        "go.app.settings.earnerSecrets.help": "كيفية تمرير بيانات الاعتماد إلى الحاويات (file أو env).",
        "go.app.settings.earnerSecrets.label": "طريقة تسليم بيانات الاعتماد",
        "go.app.settings.earnfmSupabaseAnonKey.help": "مفتاح اختياري لجامع رصيد EarnFM.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "مفتاح جامع EarnFM",
        "go.app.settings.isolation.help": "إبقاء الخدمات معزولة عن الشبكة المحلية (auto أو on أو off).",
        "go.app.settings.pidsLimit.help": "الحد الأقصى لعدد العمليات لكل حاوية.",
        "go.app.settings.pidsLimit.label": "حد العمليات في الحاوية",
        "go.app.settings.proxiedOnly.help": "رفض تشغيل الخدمات على عنوان IP المباشر لهذا الجهاز.",
        "go.app.settings.proxiedOnly.label": "الخدمات عبر الوكيل فقط",
        "go.app.settings.proxiedOnly.locked": "تم تعيين {var} لهذا التطبيق، لذلك يبقى هذا الخيار مفعّلًا. أزل المتغير وأعد تشغيل التطبيق لتغييره هنا.",
        "go.app.notify.holdDirect.message": "تعذّر إكمال تغيير: {names}. إلى أن يكتمل ذلك، قد تبدأ هذه الخدمات من عنوان IP الخاص بهذا الحاسوب. تُعاد المحاولة تلقائيًا. تحقق من أن Docker يعمل.",
        "go.app.settings.repocketFirebaseKey.help": "مفتاح اختياري لجامع رصيد Repocket.",
        "go.app.settings.repocketFirebaseKey.label": "مفتاح جامع Repocket",
        "go.app.settings.tunnelImage.help": "تخصيص صورة الحاوية لحاويات نفق الوكيل.",
        "go.app.settings.tunnelImage.label": "صورة نفق الوكيل",
    },
    "hi": {
        "go.app.settings.earnerSecrets.help": "कंटेनरों को क्रेडेंशियल कैसे भेजे जाएँ (file या env)।",
        "go.app.settings.earnerSecrets.label": "क्रेडेंशियल वितरण तरीका",
        "go.app.settings.earnfmSupabaseAnonKey.help": "EarnFM बैलेंस कलेक्टर के लिए वैकल्पिक कुंजी।",
        "go.app.settings.earnfmSupabaseAnonKey.label": "EarnFM कलेक्टर कुंजी",
        "go.app.settings.isolation.help": "सेवाओं को लोकल नेटवर्क से अलग रखें (auto, on, या off)।",
        "go.app.settings.pidsLimit.help": "प्रति कंटेनर अधिकतम प्रोसेस संख्या।",
        "go.app.settings.pidsLimit.label": "कंटेनर प्रोसेस सीमा",
        "go.app.settings.proxiedOnly.help": "इस कंप्यूटर के सीधे IP पर सेवाएँ शुरू करने से रोकें।",
        "go.app.settings.proxiedOnly.label": "केवल प्रॉक्सी वाली सेवाएँ",
        "go.app.settings.proxiedOnly.locked": "इस ऐप के लिए {var} सेट है, इसलिए यह चालू रहता है। इसे यहाँ बदलने के लिए वेरिएबल हटाएँ और ऐप फिर से शुरू करें।",
        "go.app.notify.holdDirect.message": "इनका बदलाव पूरा नहीं हो सका: {names}. इसके पूरा होने तक ये इस कंप्यूटर के अपने IP से शुरू हो सकती हैं। अपने आप फिर कोशिश होती है। देखें कि Docker चल रहा है।",
        "go.app.settings.repocketFirebaseKey.help": "Repocket बैलेंस कलेक्टर के लिए वैकल्पिक कुंजी।",
        "go.app.settings.repocketFirebaseKey.label": "Repocket कलेक्टर कुंजी",
        "go.app.settings.tunnelImage.help": "प्रॉक्सी टनल साइडकार के लिए कस्टम कंटेनर इमेज।",
        "go.app.settings.tunnelImage.label": "प्रॉक्सी टनल इमेज",
    },
    "id": {
        "go.app.settings.earnerSecrets.help": "Cara kredensial dikirim ke kontainer (file atau env).",
        "go.app.settings.earnerSecrets.label": "Pengiriman kredensial layanan",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Kunci opsional untuk kolektor saldo EarnFM.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "Kunci kolektor EarnFM",
        "go.app.settings.isolation.help": "Jauhkan layanan dari jaringan lokal (auto, on, atau off).",
        "go.app.settings.pidsLimit.help": "Jumlah maksimum proses per kontainer.",
        "go.app.settings.pidsLimit.label": "Batas proses kontainer",
        "go.app.settings.proxiedOnly.help": "Tolak menjalankan layanan pada IP langsung komputer ini.",
        "go.app.settings.proxiedOnly.label": "Hanya layanan melalui proxy",
        "go.app.settings.proxiedOnly.locked": "{var} diatur untuk aplikasi ini, jadi opsi ini tetap aktif. Hapus variabel itu dan mulai ulang aplikasi untuk mengubahnya di sini.",
        "go.app.notify.holdDirect.message": "Perubahan tidak dapat diselesaikan: {names}. Sampai itu selesai, layanan ini bisa mulai dari IP komputer ini sendiri. Ini dicoba lagi secara otomatis. Pastikan Docker berjalan.",
        "go.app.settings.repocketFirebaseKey.help": "Kunci opsional untuk kolektor saldo Repocket.",
        "go.app.settings.repocketFirebaseKey.label": "Kunci kolektor Repocket",
        "go.app.settings.tunnelImage.help": "Ganti citra kontainer untuk sidecar tunnel proxy.",
        "go.app.settings.tunnelImage.label": "Citra tunnel proxy",
    },
    "vi": {
        "go.app.settings.earnerSecrets.help": "Cách truyền thông tin đăng nhập vào container (file hoặc env).",
        "go.app.settings.earnerSecrets.label": "Cách truyền thông tin đăng nhập",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Khóa tùy chọn cho bộ thu thập số dư EarnFM.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "Khóa bộ thu thập EarnFM",
        "go.app.settings.isolation.help": "Giữ các dịch vụ tách biệt khỏi mạng cục bộ (auto, on hoặc off).",
        "go.app.settings.pidsLimit.help": "Số tiến trình tối đa cho mỗi container.",
        "go.app.settings.pidsLimit.label": "Giới hạn tiến trình container",
        "go.app.settings.proxiedOnly.help": "Từ chối khởi chạy dịch vụ trên IP trực tiếp của máy tính này.",
        "go.app.settings.proxiedOnly.label": "Chỉ chạy dịch vụ qua proxy",
        "go.app.settings.proxiedOnly.locked": "{var} đã được đặt cho ứng dụng này nên tùy chọn này luôn bật. Hãy gỡ biến đó và khởi động lại ứng dụng để thay đổi tại đây.",
        "go.app.notify.holdDirect.message": "Không thể hoàn tất thay đổi: {names}. Cho đến khi hoàn tất, các dịch vụ này có thể khởi động từ IP của chính máy tính này. Việc này sẽ tự động được thử lại. Hãy kiểm tra Docker đang chạy.",
        "go.app.settings.repocketFirebaseKey.help": "Khóa tùy chọn cho bộ thu thập số dư Repocket.",
        "go.app.settings.repocketFirebaseKey.label": "Khóa bộ thu thập Repocket",
        "go.app.settings.tunnelImage.help": "Image container tùy chỉnh cho sidecar đường hầm proxy.",
        "go.app.settings.tunnelImage.label": "Image đường hầm proxy",
    },
    "th": {
        "go.app.settings.earnerSecrets.help": "วิธีส่งข้อมูลรับรองให้คอนเทนเนอร์ (file หรือ env)",
        "go.app.settings.earnerSecrets.label": "การส่งข้อมูลรับรองไปยังคอนเทนเนอร์",
        "go.app.settings.earnfmSupabaseAnonKey.help": "คีย์เพิ่มเติมสำหรับตัวเก็บยอดเงิน EarnFM",
        "go.app.settings.earnfmSupabaseAnonKey.label": "คีย์ตัวเก็บข้อมูล EarnFM",
        "go.app.settings.isolation.help": "แยกบริการออกจากเครือข่ายท้องถิ่น (auto, on หรือ off)",
        "go.app.settings.pidsLimit.help": "จำนวนโปรเซสสูงสุดต่อคอนเทนเนอร์",
        "go.app.settings.pidsLimit.label": "จำกัดจำนวนโปรเซสของคอนเทนเนอร์",
        "go.app.settings.proxiedOnly.help": "ปฏิเสธการเริ่มบริการด้วย IP โดยตรงของเครื่องนี้",
        "go.app.settings.proxiedOnly.label": "เฉพาะบริการผ่านพร็อกซี",
        "go.app.settings.proxiedOnly.locked": "มีการตั้งค่า {var} สำหรับแอปนี้ ตัวเลือกนี้จึงเปิดอยู่เสมอ ลบตัวแปรนี้แล้วเริ่มแอปใหม่เพื่อเปลี่ยนที่นี่",
        "go.app.notify.holdDirect.message": "เปลี่ยนไม่สำเร็จ: {names} ระหว่างนี้ บริการเหล่านี้อาจเริ่มจาก IP ของคอมพิวเตอร์เครื่องนี้เองได้ ระบบจะลองใหม่โดยอัตโนมัติ ตรวจสอบว่า Docker ทำงานอยู่",
        "go.app.settings.repocketFirebaseKey.help": "คีย์เพิ่มเติมสำหรับตัวเก็บยอดเงิน Repocket",
        "go.app.settings.repocketFirebaseKey.label": "คีย์ตัวเก็บข้อมูล Repocket",
        "go.app.settings.tunnelImage.help": "กำหนดอิมเมจคอนเทนเนอร์เองสำหรับพร็อกซีทันเนล",
        "go.app.settings.tunnelImage.label": "อิมเมจของพร็อกซีทันเนล",
    },
    "fil": {
        "go.app.settings.earnerSecrets.help": "Paano ipinapasa ang mga kredensyal sa mga container (file o env).",
        "go.app.settings.earnerSecrets.label": "Paghahatid ng mga kredensyal",
        "go.app.settings.earnfmSupabaseAnonKey.help": "Opsyonal na susi para sa EarnFM balance collector.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "Susi ng EarnFM collector",
        "go.app.settings.isolation.help": "Ihiwalay ang mga serbisyo sa lokal na network (auto, on, o off).",
        "go.app.settings.pidsLimit.help": "Pinakamataas na bilang ng proseso bawat container.",
        "go.app.settings.pidsLimit.label": "Limitasyon ng proseso ng container",
        "go.app.settings.proxiedOnly.help": "Tanggihan ang pagpapatakbo ng serbisyo sa direktang IP ng computer na ito.",
        "go.app.settings.proxiedOnly.label": "Mga serbisyong may proxy lang",
        "go.app.settings.proxiedOnly.locked": "Nakatakda ang {var} para sa app na ito, kaya nananatiling naka-on ito. Alisin ito at simulan muli ang app para mabago ito rito.",
        "go.app.notify.holdDirect.message": "Hindi natapos ang pagbabago sa: {names}. Hanggang matapos iyon, maaaring magsimula ang mga ito mula sa sariling IP ng computer na ito. Kusa itong susubukang muli. Tiyaking tumatakbo ang Docker.",
        "go.app.settings.repocketFirebaseKey.help": "Opsyonal na susi para sa Repocket balance collector.",
        "go.app.settings.repocketFirebaseKey.label": "Susi ng Repocket collector",
        "go.app.settings.tunnelImage.help": "Pamalit na container image para sa mga sidecar ng proxy tunnel.",
        "go.app.settings.tunnelImage.label": "Image ng proxy tunnel",
    },
    "zh-Hans": {
        "go.app.settings.earnerSecrets.help": "向容器传递凭据的方式（file 或 env）。",
        "go.app.settings.earnerSecrets.label": "凭据传递方式",
        "go.app.settings.earnfmSupabaseAnonKey.help": "用于 EarnFM 余额采集器的可选覆盖密钥。",
        "go.app.settings.earnfmSupabaseAnonKey.label": "EarnFM 采集器密钥",
        "go.app.settings.isolation.help": "使服务与本地网络隔离（auto、on 或 off）。",
        "go.app.settings.pidsLimit.help": "每个收益容器允许的最大进程数。",
        "go.app.settings.pidsLimit.label": "容器进程数上限",
        "go.app.settings.proxiedOnly.help": "拒绝在本机直连 IP 上启动收益服务。",
        "go.app.settings.proxiedOnly.label": "仅允许代理服务",
        "go.app.settings.proxiedOnly.locked": "此应用设置了 {var}，因此该选项保持开启。请移除该变量并重新启动应用，然后再在此处更改。",
        "go.app.notify.holdDirect.message": "未能完成更改：{names}。在完成之前，这些服务可能从此电脑自身的 IP 启动。系统会自动重试。请检查 Docker 是否正在运行。",
        "go.app.settings.repocketFirebaseKey.help": "用于 Repocket 余额采集器的可选覆盖密钥。",
        "go.app.settings.repocketFirebaseKey.label": "Repocket 采集器密钥",
        "go.app.settings.tunnelImage.help": "覆盖代理隧道边车使用的容器镜像。",
        "go.app.settings.tunnelImage.label": "代理隧道镜像",
    },
    "ja": {
        "go.app.settings.earnerSecrets.help": "コンテナへ認証情報を渡す方法（file または env）。",
        "go.app.settings.earnerSecrets.label": "認証情報の受け渡し方法",
        "go.app.settings.earnfmSupabaseAnonKey.help": "EarnFM 残高コレクター用の任意の上書きキー。",
        "go.app.settings.earnfmSupabaseAnonKey.label": "EarnFM コレクターキー",
        "go.app.settings.isolation.help": "サービスをローカルネットワークから隔離します（auto、on、または off）。",
        "go.app.settings.pidsLimit.help": "コンテナごとの最大プロセス数。",
        "go.app.settings.pidsLimit.label": "コンテナのプロセス数上限",
        "go.app.settings.proxiedOnly.help": "この PC の直接 IP でのサービス起動を拒否します。",
        "go.app.settings.proxiedOnly.label": "プロキシ経由のサービスのみ",
        "go.app.settings.proxiedOnly.locked": "このアプリに {var} が設定されているため、この設定はオンのままです。ここで変更するには、変数を削除してアプリを再起動してください。",
        "go.app.notify.holdDirect.message": "変更を完了できませんでした: {names}。完了するまで、これらはこのコンピューター自身の IP から起動する可能性があります。自動的に再試行されます。Docker が動作しているか確認してください。",
        "go.app.settings.repocketFirebaseKey.help": "Repocket 残高コレクター用の任意の上書きキー。",
        "go.app.settings.repocketFirebaseKey.label": "Repocket コレクターキー",
        "go.app.settings.tunnelImage.help": "プロキシトンネル用サイドカーのコンテナイメージを上書きします。",
        "go.app.settings.tunnelImage.label": "プロキシトンネルイメージ",
    },
    "ko": {
        "go.app.settings.earnerSecrets.help": "컨테이너에 자격 증명을 전달하는 방식(file 또는 env).",
        "go.app.settings.earnerSecrets.label": "자격 증명 전달 방식",
        "go.app.settings.earnfmSupabaseAnonKey.help": "EarnFM 잔액 수집기용 선택적 재정의 키입니다.",
        "go.app.settings.earnfmSupabaseAnonKey.label": "EarnFM 수집기 키",
        "go.app.settings.isolation.help": "서비스를 로컬 네트워크에서 격리합니다(auto, on 또는 off).",
        "go.app.settings.pidsLimit.help": "컨테이너당 최대 프로세스 수입니다.",
        "go.app.settings.pidsLimit.label": "컨테이너 프로세스 제한",
        "go.app.settings.proxiedOnly.help": "이 컴퓨터의 직접 IP에서 서비스가 시작되지 않도록 차단합니다.",
        "go.app.settings.proxiedOnly.label": "프록시 전용 서비스",
        "go.app.settings.proxiedOnly.locked": "이 앱에 {var} 변수가 설정되어 있어 이 옵션은 계속 켜져 있습니다. 여기서 변경하려면 변수를 제거하고 앱을 다시 시작하세요.",
        "go.app.notify.holdDirect.message": "변경을 완료하지 못했습니다: {names}. 완료될 때까지 이 서비스들은 이 컴퓨터의 자체 IP로 시작될 수 있습니다. 자동으로 다시 시도합니다. Docker가 실행 중인지 확인하세요.",
        "go.app.settings.repocketFirebaseKey.help": "Repocket 잔액 수집기용 선택적 재정의 키입니다.",
        "go.app.settings.repocketFirebaseKey.label": "Repocket 수집기 키",
        "go.app.settings.tunnelImage.help": "프록시 터널 사이드카용 컨테이너 이미지를 재정의합니다.",
        "go.app.settings.tunnelImage.label": "프록시 터널 이미지",
    },
}


# Texts that only Rust code shows: older ones the screens no longer have, and new ones. A key without a translation
# shows its English. Remove a key here together with its last use in Rust.
RUST_ONLY: dict[str, dict[str, str]] = {
    "go.collectors.notPorted": {
        "ar": "لم يُنقل المُجمِّع الخاص بـ {slug} بعد",
        "de": "Der Collector für {slug} ist noch nicht portiert",
        "en": "Collector for {slug} is not ported yet",
        "es": "El recolector de {slug} aún no está adaptado",
        "fil": "Hindi pa nai-port ang collector para sa {slug}",
        "fr": "Le collecteur de {slug} n'est pas encore porté",
        "hi": "{slug} का कलेक्टर अभी पोर्ट नहीं हुआ है",
        "id": "Kolektor untuk {slug} belum di-port",
        "it": "Il collettore di {slug} non è ancora stato portato",
        "ja": "{slug} のコレクターはまだ移植されていません",
        "ko": "{slug}용 수집기가 아직 포팅되지 않았습니다",
        "nl": "De collector voor {slug} is nog niet overgezet",
        "pl": "Kolektor dla {slug} nie został jeszcze przeniesiony",
        "pt-BR": "O coletor de {slug} ainda não foi portado",
        "ru": "Сборщик для {slug} ещё не перенесён",
        "th": "ยังไม่ได้พอร์ตตัวเก็บข้อมูลสำหรับ {slug}",
        "tr": "{slug} için toplayıcı henüz taşınmadı",
        "uk": "Збирач для {slug} ще не перенесено",
        "vi": "Bộ thu thập cho {slug} chưa được chuyển sang",
        "zh-Hans": "{slug} 的采集器尚未移植",
    },
    "go.runtime.engine.wslNoEnginePreflight": {
        "en": "Docker Desktop must run in a signed-in Windows session, or start Docker Engine inside a WSL2 distribution.",
    },
    "go.runtime.native.changeRunning": {
        "ar": "لا يزال تغيير آخر على {name} قيد التنفيذ. لم يتغير شيء، وقد يبدأ {name} عند انتهائه. أعد المحاولة حينها.",
        "de": "Eine andere Änderung an {name} läuft noch. Es wurde nichts geändert, und {name} startet möglicherweise, wenn sie fertig ist. Versuche es dann erneut.",
        "en": "Another change of {name} is still running. Nothing was changed, and {name} may start when it finishes. Try again then.",
        "es": "Todavía hay otro cambio de {name} en curso. No se ha cambiado nada y {name} puede iniciarse cuando termine. Vuelve a intentarlo entonces.",
        "fil": "May isa pang pagbabago sa {name} na tumatakbo pa. Walang binago, at maaaring magsimula ang {name} kapag natapos ito. Subukang muli pagkatapos.",
        "fr": "Une autre modification de {name} est encore en cours. Rien n'a été modifié, et {name} peut démarrer lorsqu'elle se terminera. Réessayez à ce moment-là.",
        "hi": "{name} में एक और बदलाव अभी चल रहा है। कुछ भी नहीं बदला गया, और उसके पूरा होने पर {name} शुरू हो सकता है। तब फिर से कोशिश करें।",
        "id": "Perubahan lain pada {name} masih berjalan. Tidak ada yang diubah, dan {name} mungkin dimulai setelah perubahan itu selesai. Coba lagi setelahnya.",
        "it": "Un'altra modifica di {name} è ancora in corso. Non è stato modificato nulla e {name} potrebbe avviarsi al termine. Riprova allora.",
        "ja": "{name} に対する別の変更がまだ実行中です。何も変更されていません。その変更が終わると {name} が起動する場合があります。終わってからもう一度お試しください。",
        "ko": "{name}에 대한 다른 변경이 아직 진행 중입니다. 변경된 내용은 없으며, 그 작업이 끝나면 {name}이(가) 시작될 수 있습니다. 그때 다시 시도하세요.",
        "nl": "Een andere wijziging van {name} is nog bezig. Er is niets gewijzigd en {name} kan starten wanneer die klaar is. Probeer het dan opnieuw.",
        "pl": "Inna zmiana usługi {name} jeszcze trwa. Nic nie zostało zmienione, a {name} może się uruchomić po jej zakończeniu. Spróbuj wtedy ponownie.",
        "pt-BR": "Outra alteração de {name} ainda está em andamento. Nada foi alterado, e {name} pode iniciar quando ela terminar. Tente novamente depois disso.",
        "ru": "Другое изменение {name} ещё выполняется. Ничего не изменено, и {name} может запуститься после его завершения. Тогда повторите попытку.",
        "th": "การเปลี่ยนแปลงอื่นของ {name} ยังดำเนินอยู่ ไม่มีอะไรถูกเปลี่ยน และ {name} อาจเริ่มทำงานเมื่อการเปลี่ยนแปลงนั้นเสร็จสิ้น โปรดลองอีกครั้งในตอนนั้น",
        "tr": "{name} için başka bir değişiklik hâlâ sürüyor. Hiçbir şey değiştirilmedi ve bittiğinde {name} başlayabilir. O zaman yeniden deneyin.",
        "uk": "Інша зміна {name} ще триває. Нічого не змінено, і {name} може запуститися після її завершення. Тоді спробуйте ще раз.",
        "vi": "Một thay đổi khác của {name} vẫn đang chạy. Chưa có gì bị thay đổi, và {name} có thể khởi động khi thay đổi đó kết thúc. Hãy thử lại lúc đó.",
        "zh-Hans": "{name} 的另一项更改仍在进行中。未作任何更改，该更改完成后 {name} 可能会启动。请届时重试。",
    },
    "go.runtime.native.lockBroken": {
        "ar": "لا يستطيع CashPilot التأكد من أن لا شيء آخر يغيّر {name}، لذلك لم يتغير شيء: {error}",
        "de": "CashPilot kann nicht sicherstellen, dass nichts anderes {name} gerade ändert. Deshalb wurde nichts geändert: {error}",
        "en": "CashPilot cannot make sure that nothing else is changing {name}, so nothing was changed: {error}",
        "es": "CashPilot no puede asegurarse de que nada más esté cambiando {name}, así que no se ha cambiado nada: {error}",
        "fil": "Hindi matiyak ng CashPilot na walang ibang nagbabago sa {name}, kaya walang binago: {error}",
        "fr": "CashPilot ne peut pas s'assurer que rien d'autre ne modifie {name}, donc rien n'a été modifié : {error}",
        "hi": "CashPilot यह पक्का नहीं कर सकता कि कोई और {name} को नहीं बदल रहा है, इसलिए कुछ भी नहीं बदला गया: {error}",
        "id": "CashPilot tidak dapat memastikan bahwa tidak ada hal lain yang sedang mengubah {name}, jadi tidak ada yang diubah: {error}",
        "it": "CashPilot non può assicurarsi che nient'altro stia modificando {name}, quindi non è stato modificato nulla: {error}",
        "ja": "ほかに {name} を変更しているものがないことを CashPilot が確認できないため、何も変更されていません: {error}",
        "ko": "다른 작업이 {name}을(를) 변경하고 있지 않은지 CashPilot이 확인할 수 없어 아무것도 변경하지 않았습니다: {error}",
        "nl": "CashPilot kan niet nagaan of iets anders {name} wijzigt, dus er is niets gewijzigd: {error}",
        "pl": "CashPilot nie może upewnić się, że nic innego nie zmienia usługi {name}, więc nic nie zostało zmienione: {error}",
        "pt-BR": "O CashPilot não consegue garantir que nada mais esteja alterando {name}, então nada foi alterado: {error}",
        "ru": "CashPilot не может убедиться, что {name} не изменяется кем-то ещё, поэтому ничего не изменено: {error}",
        "th": "CashPilot ไม่สามารถยืนยันได้ว่าไม่มีสิ่งอื่นกำลังเปลี่ยนแปลง {name} จึงไม่มีอะไรถูกเปลี่ยน: {error}",
        "tr": "CashPilot, {name} üzerinde başka bir şeyin değişiklik yapmadığından emin olamıyor, bu yüzden hiçbir şey değiştirilmedi: {error}",
        "uk": "CashPilot не може переконатися, що {name} не змінює щось інше, тому нічого не змінено: {error}",
        "vi": "CashPilot không thể chắc chắn rằng không có gì khác đang thay đổi {name}, nên chưa có gì bị thay đổi: {error}",
        "zh-Hans": "CashPilot 无法确认没有其他程序正在更改 {name}，因此未作任何更改：{error}",
    },
    "go.runtime.native.stopNotSaved": {
        "ar": "{name} متوقف الآن، لكن تعذر على CashPilot حفظ ذلك. قد يبدأ مجددًا من تلقاء نفسه أو مع التطبيق. أوقفه مرة أخرى للتأكد. {error}",
        "de": "{name} ist jetzt gestoppt, aber CashPilot konnte das nicht speichern. Es startet möglicherweise von selbst oder mit der App wieder. Stoppe es zur Sicherheit noch einmal. {error}",
        "en": "{name} is stopped now, but CashPilot could not save that. It may start again by itself or with the app. Stop it again to be sure. {error}",
        "es": "{name} está detenido ahora, pero CashPilot no ha podido guardarlo. Puede volver a iniciarse solo o con la aplicación. Detenlo otra vez para asegurarte. {error}",
        "fil": "Nakahinto na ngayon ang {name}, pero hindi ito na-save ng CashPilot. Maaari itong magsimulang muli nang kusa o kasabay ng app. Ihinto itong muli para makasiguro. {error}",
        "fr": "{name} est arrêté maintenant, mais CashPilot n'a pas pu l'enregistrer. Il peut redémarrer de lui-même ou avec l'application. Arrêtez-le à nouveau pour en être sûr. {error}",
        "hi": "{name} अब रुक गया है, लेकिन CashPilot इसे सहेज नहीं सका। यह अपने आप या ऐप के साथ फिर से शुरू हो सकता है। पक्का करने के लिए इसे फिर से रोकें। {error}",
        "id": "{name} sekarang berhenti, tetapi CashPilot tidak dapat menyimpannya. Layanan ini mungkin dimulai lagi dengan sendirinya atau bersama aplikasi. Hentikan sekali lagi untuk memastikan. {error}",
        "it": "{name} ora è fermo, ma CashPilot non è riuscito a salvarlo. Potrebbe riavviarsi da solo o con l'app. Fermalo di nuovo per sicurezza. {error}",
        "ja": "{name} は停止しましたが、CashPilot はそれを保存できませんでした。自動的に、またはアプリと一緒に再び起動する場合があります。念のため、もう一度停止してください。{error}",
        "ko": "{name}은(는) 지금 중지되었지만 CashPilot이 이를 저장하지 못했습니다. 저절로 또는 앱과 함께 다시 시작될 수 있습니다. 확실히 하려면 다시 중지하세요. {error}",
        "nl": "{name} is nu gestopt, maar CashPilot kon dat niet opslaan. Het kan vanzelf of met de app weer starten. Stop het voor de zekerheid opnieuw. {error}",
        "pl": "Usługa {name} jest teraz zatrzymana, ale CashPilot nie mógł tego zapisać. Może uruchomić się ponownie sama lub razem z aplikacją. Dla pewności zatrzymaj ją jeszcze raz. {error}",
        "pt-BR": "{name} está parado agora, mas o CashPilot não conseguiu salvar isso. Ele pode iniciar novamente sozinho ou com o aplicativo. Pare-o de novo para ter certeza. {error}",
        "ru": "{name} сейчас остановлен, но CashPilot не смог это сохранить. Он может снова запуститься сам или вместе с приложением. Для надёжности остановите его ещё раз. {error}",
        "th": "{name} หยุดแล้วในตอนนี้ แต่ CashPilot บันทึกไม่ได้ บริการอาจเริ่มใหม่เองหรือเริ่มพร้อมกับแอป โปรดหยุดอีกครั้งเพื่อความแน่ใจ {error}",
        "tr": "{name} şimdi durduruldu, ancak CashPilot bunu kaydedemedi. Kendiliğinden veya uygulamayla birlikte yeniden başlayabilir. Emin olmak için yeniden durdurun. {error}",
        "uk": "{name} зараз зупинено, але CashPilot не зміг це зберегти. Він може знову запуститися сам або разом із застосунком. Для певності зупиніть його ще раз. {error}",
        "vi": "{name} hiện đã dừng, nhưng CashPilot không lưu được điều đó. Dịch vụ có thể tự khởi động lại hoặc khởi động cùng ứng dụng. Hãy dừng lại lần nữa để chắc chắn. {error}",
        "zh-Hans": "{name} 现已停止，但 CashPilot 无法保存此状态。它可能会自行或随应用再次启动。为保险起见，请再次停止它。{error}",
    },
    "go.runtime.native.stopNotConfirmed": {
        "ar": "لم يتمكن CashPilot من التأكد من توقف {name}، وقد يكون لا يزال قيد التشغيل. حاول مرة أخرى، أو أعد تشغيل الكمبيوتر أولاً. {error}",
        "de": "CashPilot konnte nicht feststellen, ob {name} gestoppt ist. Es läuft vielleicht noch. Versuche es noch einmal oder starte vorher den Computer neu. {error}",
        "en": "CashPilot could not confirm that {name} has stopped. It may still be running. Try again, or restart the computer first. {error}",
        "es": "CashPilot no pudo confirmar que {name} se haya detenido. Puede que siga en ejecución. Inténtalo otra vez o reinicia antes el ordenador. {error}",
        "fil": "Hindi makumpirma ng CashPilot na huminto na ang {name}. Maaaring tumatakbo pa ito. Subukang muli, o i-restart muna ang computer. {error}",
        "fr": "CashPilot n'a pas pu confirmer que {name} est arrêté. Il est peut-être encore en cours d'exécution. Réessayez ou redémarrez d'abord l'ordinateur. {error}",
        "hi": "CashPilot यह पुष्टि नहीं कर सका कि {name} रुक गया है। हो सकता है कि वह अब भी चल रहा हो। फिर से कोशिश करें या पहले कंप्यूटर को रीस्टार्ट करें। {error}",
        "id": "CashPilot tidak dapat memastikan bahwa {name} sudah berhenti. Layanan ini mungkin masih berjalan. Coba lagi, atau mulai ulang komputer terlebih dahulu. {error}",
        "it": "CashPilot non ha potuto confermare che {name} sia fermo. Potrebbe essere ancora in esecuzione. Riprova oppure riavvia prima il computer. {error}",
        "ja": "CashPilot は {name} が停止したことを確認できませんでした。まだ実行中の可能性があります。もう一度試すか、先にコンピューターを再起動してください。{error}",
        "ko": "CashPilot에서 {name}이(가) 중지되었는지 확인하지 못했습니다. 아직 실행 중일 수 있습니다. 다시 시도하거나 먼저 컴퓨터를 다시 시작하세요. {error}",
        "nl": "CashPilot kon niet bevestigen dat {name} is gestopt. Het draait misschien nog. Probeer het opnieuw of start eerst de computer opnieuw op. {error}",
        "pl": "CashPilot nie może potwierdzić, że usługa {name} jest zatrzymana. Może nadal działać. Spróbuj ponownie albo najpierw uruchom ponownie komputer. {error}",
        "pt-BR": "O CashPilot não conseguiu confirmar que {name} parou. Ele ainda pode estar em execução. Tente novamente ou reinicie o computador primeiro. {error}",
        "ru": "CashPilot не удалось подтвердить, что {name} остановлен. Возможно, он ещё работает. Попробуйте ещё раз или сначала перезагрузите компьютер. {error}",
        "th": "CashPilot ยืนยันไม่ได้ว่า {name} หยุดแล้ว บริการนี้อาจยังทำงานอยู่ ลองอีกครั้ง หรือรีสตาร์ทคอมพิวเตอร์ก่อน {error}",
        "tr": "CashPilot, {name} hizmetinin durduğunu doğrulayamadı. Hâlâ çalışıyor olabilir. Yeniden deneyin veya önce bilgisayarı yeniden başlatın. {error}",
        "uk": "CashPilot не вдалося підтвердити, що {name} зупинено. Можливо, він ще працює. Спробуйте ще раз або спочатку перезавантажте комп'ютер. {error}",
        "vi": "CashPilot không thể xác nhận {name} đã dừng. Dịch vụ có thể vẫn đang chạy. Hãy thử lại hoặc khởi động lại máy tính trước. {error}",
        "zh-Hans": "CashPilot 无法确认 {name} 已停止。它可能仍在运行。请重试，或先重启计算机。{error}",
    },
    "go.runtime.native.removeNotSaved": {
        "ar": "تم إيقاف {name} وحذف ملفاته، لكنه لا يزال في القائمة. أزله مرة أخرى. {error}",
        "de": "{name} ist gestoppt und seine Dateien sind gelöscht, aber es steht noch in der Liste. Entferne es noch einmal. {error}",
        "en": "{name} is stopped and its files are deleted, but it is still in the list. Remove it again. {error}",
        "es": "{name} está detenido y sus archivos se han eliminado, pero sigue en la lista. Elimínalo otra vez. {error}",
        "fil": "Nakahinto na ang {name} at nabura na ang mga file nito, pero nasa listahan pa rin ito. Alisin itong muli. {error}",
        "fr": "{name} est arrêté et ses fichiers sont supprimés, mais il figure encore dans la liste. Supprimez-le à nouveau. {error}",
        "hi": "{name} रुक गया है और उसकी फ़ाइलें हटा दी गई हैं, लेकिन वह अब भी सूची में है। उसे फिर से हटाएँ। {error}",
        "id": "{name} sudah berhenti dan berkasnya sudah dihapus, tetapi masih ada di daftar. Hapus sekali lagi. {error}",
        "it": "{name} è fermo e i suoi file sono stati eliminati, ma è ancora nell'elenco. Rimuovilo di nuovo. {error}",
        "ja": "{name} は停止し、ファイルも削除されましたが、まだ一覧に残っています。もう一度削除してください。{error}",
        "ko": "{name}은(는) 중지되었고 파일도 삭제되었지만 아직 목록에 있습니다. 다시 제거하세요. {error}",
        "nl": "{name} is gestopt en de bestanden zijn verwijderd, maar het staat nog in de lijst. Verwijder het opnieuw. {error}",
        "pl": "Usługa {name} jest zatrzymana, a jej pliki usunięte, ale nadal jest na liście. Usuń ją ponownie. {error}",
        "pt-BR": "{name} está parado e seus arquivos foram excluídos, mas ele ainda está na lista. Remova-o novamente. {error}",
        "ru": "{name} остановлен, его файлы удалены, но он всё ещё в списке. Удалите его ещё раз. {error}",
        "th": "{name} หยุดแล้วและไฟล์ถูกลบแล้ว แต่ยังอยู่ในรายการ โปรดนำออกอีกครั้ง {error}",
        "tr": "{name} durduruldu ve dosyaları silindi, ancak hâlâ listede. Yeniden kaldırın. {error}",
        "uk": "{name} зупинено, його файли видалено, але він досі у списку. Видаліть його ще раз. {error}",
        "vi": "{name} đã dừng và các tệp của dịch vụ đã bị xóa, nhưng dịch vụ vẫn còn trong danh sách. Hãy gỡ lại lần nữa. {error}",
        "zh-Hans": "{name} 已停止，其文件已删除，但它仍在列表中。请再次移除它。{error}",
    },
}


def source_hash(english: str) -> str:
    return hashlib.sha256(english.encode("utf-8")).hexdigest()[:12]


def build_messages(desktop: Path) -> bytes:
    locales_dir = desktop / "frontend" / "src" / "locales"
    hashes_dir = desktop / "i18n" / "source-hashes"
    english: dict[str, str] = json.loads((locales_dir / "en.json").read_text(encoding="utf-8"))

    out: dict[str, dict[str, str]] = {}
    for code in LOCALES:
        messages: dict[str, str] = json.loads((locales_dir / f"{code}.json").read_text(encoding="utf-8"))
        # The Rust side reads a map of texts, and one other value would lose every language.
        if wrong := sorted(key for key, value in messages.items() if not isinstance(value, str)):
            raise SystemExit(f"{code}: not a text: {', '.join(wrong)}")
        if code != "en":
            hash_file = hashes_dir / f"{code}.json"
            if hash_file.exists():
                hashes: dict[str, str] = json.loads(hash_file.read_text(encoding="utf-8"))
                for key, stored in hashes.items():
                    if key in messages and stored != source_hash(english.get(key, "")):
                        del messages[key]
        added = OVERLAY_4_0[code] | {key: texts[code] for key, texts in RUST_ONLY.items() if code in texts}
        if both := added.keys() & messages.keys():
            raise SystemExit(f"{code}: in the locale file and in this script: {sorted(both)}")
        messages.update(added)
        out[code] = dict(sorted(messages.items()))

    return json.dumps(out, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--desktop",
        type=Path,
        default=Path(__file__).resolve().parents[3] / "apps" / "desktop",
        help="Folder with frontend/src/locales and i18n/source-hashes.",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=Path(__file__).resolve().parent / "desktop_messages.json",
        help="Output path for desktop_messages.json.",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify that --out matches the regenerated bytes without writing.",
    )
    args = parser.parse_args()

    generated = build_messages(args.desktop)
    if args.check:
        existing = args.out.read_bytes()
        if generated != existing:
            sys.stderr.write(f"mismatch: regenerated {len(generated)} bytes vs existing {len(existing)} bytes\n")
            return 1
        print(f"OK: {args.out} matches byte-for-byte ({len(generated)} bytes)")
        return 0

    args.out.write_bytes(generated)
    print(f"Wrote {args.out} ({len(generated)} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
