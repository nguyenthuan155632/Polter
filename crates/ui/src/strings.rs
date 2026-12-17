//! Localization tables: one key list and one value block per language, newline-delimited.
//! `{app}` stands for the app name and is replaced with `polter_brand::APP_NAME` when the tables are built.

/// Keys of every language block, in order.
pub(crate) const KEY_LIST: &str = "\
menu.local\n\
menu.connected\n\
menu.looking\n\
menu.noPeers\n\
menu.controlling\n\
menu.unavailable\n\
menu.open\n\
menu.connectTailscale\n\
menu.checkUpdates\n\
menu.updateAvailable\n\
menu.quit\n\
status.connected\n\
status.ready\n\
status.setupNeeded\n\
status.offline\n\
perm.title\n\
perm.screenName\n\
perm.screenDesc\n\
perm.accessibilityName\n\
perm.accessibilityDesc\n\
perm.grant\n\
perm.granted\n\
share.title\n\
share.scanOrCopy\n\
share.connecting\n\
share.copied\n\
share.copyLink\n\
tailscale.httpsRequired\n\
tailscale.openConsole\n\
direct.title\n\
direct.active\n\
direct.inactive\n\
direct.rotateHelp\n\
direct.portTooltip\n\
direct.portTitle\n\
direct.portApply\n\
direct.portHint\n\
direct.portInvalid\n\
devices.title\n\
devices.looking\n\
devices.emptyTitle\n\
devices.emptySub\n\
devices.controlling\n\
devices.online\n\
devices.offline\n\
devices.connect\n\
devices.connected\n\
devices.show\n\
footer.remoteUnlock\n\
footer.remoteUnlockHelp\n\
footer.launchAtLogin\n\
update.downloading\n\
update.verifying\n\
update.installing\n\
update.upToDateTitle\n\
update.upToDateBody\n\
update.ok\n\
ai.copy\n\
ai.copied\n\
devices.wake\n\
devices.wakeSentVia\n\
devices.wakeNoRelay\n\
devices.wakeFailed\n\
time.justNow\n\
time.minAgo\n\
time.hourAgo\n\
time.dayAgo";

/// English-only technical/backend strings (lookups fall back to English automatically).
pub(crate) const ENGLISH_EXTRAS: &[(&str, &str)] = &[
    (
        "direct.noInterface",
        "No network interface has an IPv4 address",
    ),
    ("devices.errorTitle", "Your devices couldn’t be listed"),
    ("update.checkFailedTitle", "Couldn’t check for updates"),
    ("alert.openFailed", "{name} didn’t open"),
    (
        "alert.checkTailscale",
        "Make sure both devices are online in Tailscale.",
    ),
    (
        "ai.directFailed",
        "This port can’t be used for the direct network.",
    ),
    (
        "ai.tailscaleFailed",
        "Something went wrong while connecting to Tailscale.",
    ),
    ("ai.updateFailed", "The update didn’t finish."),
];

/// Language code and its newline-delimited value block, in the order of `KEY_LIST`.
pub(crate) const LANGUAGE_TABLES: &[(&str, &str)] = &[
    (
        "en",
        "\
{app} · Local\n\
{app} · {count} connected\n\
Looking for desktops…\n\
No other {app} desktops online\n\
{name} · Controlling this Mac\n\
{name} · Unavailable\n\
Open {app}…\n\
Connect to Tailscale\n\
Check for Updates…\n\
Update Available (v{version})…\n\
Quit {app}\n\
{count} connected\n\
Ready\n\
Setup needed\n\
Offline\n\
macOS permissions needed\n\
Screen Recording\n\
View this Mac’s screen\n\
Accessibility\n\
Control mouse and keyboard\n\
Grant\n\
Granted\n\
Share This Mac\n\
Scan with your phone, or copy the link\n\
Connecting to Tailscale…\n\
Copied\n\
Copy Link\n\
Enable HTTPS Certificates in Tailscale Admin\n\
Open Console\n\
Direct Network\n\
All interfaces active · choose an address to share\n\
Also allow Wi-Fi, EasyTier, NetBird, or WireGuard\n\
Reset access token and sign out existing browsers\n\
Click to change port\n\
Direct Network Port\n\
Apply\n\
1024-65535 (excluding 7443 and 17581)\n\
Enter a port between 1024 and 65535 (not 7443 or 17581).\n\
My Devices\n\
Looking for your other Macs…\n\
No other devices yet\n\
Open {app} on another Mac to connect in one click, or scan the QR code above from your phone.\n\
Controlling this Mac\n\
Online\n\
Offline\n\
Connect\n\
Connected\n\
Show\n\
Remote unlock\n\
Allow typing your password remotely on the macOS Lock Screen\n\
Launch at login\n\
Downloading v{version}… {pct}%\n\
Verifying update…\n\
Installing & restarting…\n\
You’re up to date\n\
{app} {version} is currently the newest version available.\n\
OK\n\
Copy for AI\n\
Copied · Paste to AI\n\
Wake\n\
Wake packet sent via {host}\n\
No LAN relay\n\
Wake failed\n\
just now\n\
{n}m ago\n\
{n}h ago\n\
{n}d ago",
    ),
    (
        "zh-Hans",
        "\
{app} · 仅本地\n\
{app} · {count} 个已连接\n\
正在查找设备…\n\
暂无其他在线 {app} 设备\n\
{name} · 正在控制此 Mac\n\
{name} · 不可用\n\
打开 {app}…\n\
连接 Tailscale\n\
检查更新…\n\
发现新版本 (v{version})…\n\
退出 {app}\n\
{count} 个已连接\n\
就绪\n\
待授权\n\
离线\n\
需要 macOS 权限\n\
屏幕录制\n\
查看此 Mac 的屏幕画面\n\
辅助功能\n\
远程控制鼠标与键盘\n\
去授权\n\
已授权\n\
共享此 Mac\n\
用手机扫码，或复制链接\n\
正在连接 Tailscale…\n\
已复制\n\
复制链接\n\
请在 Tailscale 控制台开启 HTTPS 证书\n\
打开控制台\n\
直连网络\n\
所有网卡已启用 · 选择要分享的地址\n\
同时支持 Wi-Fi、EasyTier、NetBird 或 WireGuard\n\
重置访问令牌并注销已登录的浏览器\n\
点击修改端口\n\
直连网络端口\n\
应用\n\
1024-65535（不含 7443 与 17581）\n\
请输入 1024 至 65535 之间的端口（不能为 7443 或 17581）。\n\
我的设备\n\
正在查找其他设备…\n\
暂无其他设备\n\
在另一台电脑打开 {app} 即可一键连接，或用手机扫描上方二维码。\n\
正在控制此 Mac\n\
在线\n\
离线\n\
连接\n\
已连接\n\
切换\n\
远程解锁\n\
允许在 macOS 锁屏界面远程输入密码\n\
开机自启\n\
正在下载 v{version}… {pct}%\n\
正在校验安装包…\n\
正在安装并重启…\n\
已是最新版本\n\
{app} {version} 已是当前最新版本。\n\
好\n\
复制给 AI 排错\n\
已复制 · 粘贴给 AI\n\
唤醒\n\
已通过 {host} 发送唤醒包\n\
无同网段中继\n\
唤醒失败\n\
刚刚\n\
{n} 分钟前\n\
{n} 小时前\n\
{n} 天前",
    ),
    (
        "zh-Hant",
        "\
{app} · 僅本機\n\
{app} · {count} 個已連線\n\
正在搜尋裝置…\n\
目前無其他線上 {app} 裝置\n\
{name} · 正在控制此 Mac\n\
{name} · 無法使用\n\
開啟 {app}…\n\
連線至 Tailscale\n\
檢查更新…\n\
有新版本可用 (v{version})…\n\
結束 {app}\n\
{count} 個已連線\n\
就緒\n\
待授權\n\
離線\n\
需要 macOS 權限\n\
螢幕錄製\n\
檢視此 Mac 的螢幕畫面\n\
輔助使用\n\
遠端控制滑鼠與鍵盤\n\
前往授權\n\
已授權\n\
分享此 Mac\n\
用手機掃碼，或複製連結\n\
正在連線至 Tailscale…\n\
已複製\n\
複製連結\n\
請在 Tailscale 控制台開啟 HTTPS 憑證\n\
開啟控制台\n\
直連網路\n\
所有介面已啟用 · 選擇要分享的位址\n\
同時支援 Wi-Fi、EasyTier、NetBird 或 WireGuard\n\
重設存取權杖並登出現有瀏覽器\n\
點擊變更連接埠\n\
直連網路連接埠\n\
套用\n\
1024-65535（不含 7443 與 17581）\n\
請輸入 1024 至 65535 之間的連接埠（不可為 7443 或 17581）。\n\
我的裝置\n\
正在搜尋其他裝置…\n\
尚無其他裝置\n\
在另一台電腦開啟 {app} 即可一鍵連線，或用手機掃描上方 QR 碼。\n\
正在控制此 Mac\n\
線上\n\
離線\n\
連線\n\
已連線\n\
切換\n\
遠端解鎖\n\
允許在 macOS 鎖定畫面遠端輸入密碼\n\
登入時啟動\n\
正在下載 v{version}… {pct}%\n\
正在驗證更新…\n\
正在安裝並重新啟動…\n\
已是最新版本\n\
{app} {version} 已是目前最新版本。\n\
好\n\
複製給 AI 排錯\n\
已複製 · 貼給 AI\n\
喚醒\n\
已透過 {host} 傳送喚醒封包\n\
無同網段中繼\n\
喚醒失敗\n\
剛剛\n\
{n} 分鐘前\n\
{n} 小時前\n\
{n} 天前",
    ),
    (
        "ja",
        "\
{app} · ローカル\n\
{app} · {count} 件接続中\n\
デバイスを検索中…\n\
他にオンラインの {app} デバイスはありません\n\
{name} · この Mac を操作中\n\
{name} · 利用不可\n\
{app} を開く…\n\
Tailscale に接続\n\
アップデートを確認…\n\
アップデートあり (v{version})…\n\
{app} を終了\n\
{count} 件接続中\n\
準備完了\n\
設定が必要\n\
オフライン\n\
macOS の権限が必要です\n\
画面収録\n\
この Mac の画面を表示\n\
アクセシビリティ\n\
マウスとキーボードを操作\n\
許可\n\
許可済み\n\
この Mac を共有\n\
スマホでスキャンするか、リンクをコピー\n\
Tailscale に接続中…\n\
コピー済み\n\
リンクをコピー\n\
Tailscale 管理画面で HTTPS 証明書を有効にしてください\n\
管理画面を開く\n\
ダイレクト接続\n\
全インターフェース有効 · 共有するアドレスを選択\n\
Wi-Fi、EasyTier、NetBird、WireGuard にも対応\n\
アクセストークンをリセットし既存ブラウザを切断\n\
クリックしてポートを変更\n\
ダイレクトネットワークポート\n\
適用\n\
1024-65535（7443 と 17581 を除く）\n\
1024〜65535 のポートを入力してください（7443・17581 は不可）。\n\
マイデバイス\n\
他のデバイスを検索中…\n\
他のデバイスがまだありません\n\
別の Mac で {app} を開いてワンクリック接続するか、上の QR コードをスキャンしてください。\n\
この Mac を操作中\n\
オンライン\n\
オフライン\n\
接続\n\
接続済み\n\
表示\n\
リモートロック解除\n\
macOS のロック画面でリモートからパスワード入力を許可\n\
ログイン時に起動\n\
v{version} をダウンロード中… {pct}%\n\
アップデートを検証中…\n\
インストールして再起動中…\n\
最新バージョンです\n\
{app} {version} は現在最新です。\n\
OK\n\
AI にコピーして診断\n\
コピー済み · AI に貼り付け\n\
スリープ解除\n\
{host} 経由でウェイクパケットを送信しました\n\
同一LANに中継なし\n\
ウェイク失敗\n\
たった今\n\
{n}分前\n\
{n}時間前\n\
{n}日前",
    ),
    (
        "ko",
        "\
{app} · 로컬\n\
{app} · {count}개 연결됨\n\
데스크톱 검색 중…\n\
온라인 상태인 다른 {app} 기기가 없습니다\n\
{name} · 이 Mac 제어 중\n\
{name} · 사용 불가\n\
{app} 열기…\n\
Tailscale 연결\n\
업데이트 확인…\n\
업데이트 가능 (v{version})…\n\
{app} 종료\n\
{count}개 연결됨\n\
준비됨\n\
설정 필요\n\
오프라인\n\
macOS 권한 필요\n\
화면 기록\n\
이 Mac 화면 보기\n\
손쉬운 사용\n\
마우스 및 키보드 제어\n\
허용\n\
허용됨\n\
이 Mac 공유\n\
휴대폰으로 스캔하거나 링크 복사\n\
Tailscale에 연결 중…\n\
복사됨\n\
링크 복사\n\
Tailscale 관리 콘솔에서 HTTPS 인증서를 활성화하세요\n\
콘솔 열기\n\
직접 네트워크\n\
모든 인터페이스 활성 · 공유할 주소 선택\n\
Wi-Fi, EasyTier, NetBird 또는 WireGuard 허용\n\
액세스 토큰 재설정 및 기존 브라우저 로그아웃\n\
클릭하여 포트 변경\n\
직접 네트워크 포트\n\
적용\n\
1024-65535 (7443, 17581 제외)\n\
1024~65535 사이의 포트를 입력하세요 (7443, 17581 제외).\n\
내 기기\n\
다른 Mac 검색 중…\n\
다른 기기가 아직 없습니다\n\
다른 Mac에서 {app}를 열어 원클릭으로 연결하거나 위 QR 코드를 스캔하세요.\n\
이 Mac 제어 중\n\
온라인\n\
오프라인\n\
연결\n\
연결됨\n\
전환\n\
원격 잠금 해제\n\
macOS 잠금 화면에서 원격으로 암호 입력 허용\n\
로그인 시 실행\n\
v{version} 다운로드 중… {pct}%\n\
업데이트 확인 중…\n\
설치 및 재시작 중…\n\
최신 버전입니다\n\
{app} {version}은(는) 현재 최신 버전입니다.\n\
확인\n\
AI에 복사하여 해결\n\
복사됨 · AI에 붙여넣기\n\
깨우기\n\
{host}을(를) 통해 깨우기 패킷을 보냈습니다\n\
같은 LAN 릴레이 없음\n\
깨우기 실패\n\
방금 전\n\
{n}분 전\n\
{n}시간 전\n\
{n}일 전",
    ),
    (
        "de",
        "\
{app} · Lokal\n\
{app} · {count} verbunden\n\
Suche Desktops…\n\
Keine weiteren {app}-Geräte online\n\
{name} · Steuert diesen Mac\n\
{name} · Nicht verfügbar\n\
{app} öffnen…\n\
Mit Tailscale verbinden\n\
Nach Updates suchen…\n\
Update verfügbar (v{version})…\n\
{app} beenden\n\
{count} verbunden\n\
Bereit\n\
Einrichtung\n\
Offline\n\
macOS-Berechtigungen erforderlich\n\
Bildschirmaufnahme\n\
Bildschirm anzeigen\n\
Bedienungshilfen\n\
Maus & Tastatur steuern\n\
Erlauben\n\
Erlaubt\n\
Diesen Mac teilen\n\
Mit dem Handy scannen oder Link kopieren\n\
Verbinde mit Tailscale…\n\
Kopiert\n\
Link kopieren\n\
HTTPS-Zertifikate in der Tailscale-Konsole aktivieren\n\
Konsole öffnen\n\
Direktnetzwerk\n\
Alle Schnittstellen aktiv · Adresse zum Teilen wählen\n\
Auch WLAN, EasyTier, NetBird oder WireGuard zulassen\n\
Zugriffstoken zurücksetzen und aktive Browser abmelden\n\
Klicken zum Ändern des Ports\n\
Direct-Network-Port\n\
Anwenden\n\
1024-65535 (ohne 7443 und 17581)\n\
Gib einen Port zwischen 1024 und 65535 ein (nicht 7443 oder 17581).\n\
Meine Geräte\n\
Suche nach anderen Macs…\n\
Noch keine anderen Geräte\n\
Öffnen Sie {app} auf einem anderen Mac oder scannen Sie den QR-Code oben.\n\
Steuert diesen Mac\n\
Online\n\
Offline\n\
Verbinden\n\
Verbunden\n\
Anzeigen\n\
Fernentsperrung\n\
Passworteingabe auf dem macOS-Sperrbildschirm erlauben\n\
Beim Start öffnen\n\
Lade v{version}… {pct}%\n\
Überprüfe Update…\n\
Installiere & starte neu…\n\
Aktuell\n\
{app} {version} ist die neueste Version.\n\
OK\n\
Für KI kopieren\n\
Kopiert · In KI einfügen\n\
Aufwecken\n\
Wake-Paket über {host} gesendet\n\
Kein LAN-Relay\n\
Aufwecken fehlgeschlagen\n\
gerade eben\n\
vor {n} Min.\n\
vor {n} Std.\n\
vor {n} T.",
    ),
    (
        "fr",
        "\
{app} · Local\n\
{app} · {count} connecté(s)\n\
Recherche d’appareils…\n\
Aucun autre appareil {app} en ligne\n\
{name} · Contrôle ce Mac\n\
{name} · Indisponible\n\
Ouvrir {app}…\n\
Se connecter à Tailscale\n\
Rechercher des mises à jour…\n\
Mise à jour disponible (v{version})…\n\
Quitter {app}\n\
{count} connecté(s)\n\
Prêt\n\
Configuration\n\
Hors ligne\n\
Autorisations macOS requises\n\
Enregistrement d’écran\n\
Afficher l’écran de ce Mac\n\
Accessibilité\n\
Contrôler souris et clavier\n\
Autoriser\n\
Autorisé\n\
Partager ce Mac\n\
Scannez avec votre téléphone ou copiez le lien\n\
Connexion à Tailscale…\n\
Copié\n\
Copier le lien\n\
Activez les certificats HTTPS dans la console Tailscale\n\
Ouvrir la console\n\
Réseau direct\n\
Toutes les interfaces actives · choisissez une adresse\n\
Autoriser aussi Wi-Fi, EasyTier, NetBird ou WireGuard\n\
Réinitialiser le jeton et déconnecter les navigateurs\n\
Cliquer pour modifier le port\n\
Port du réseau direct\n\
Appliquer\n\
1024-65535 (hors 7443 et 17581)\n\
Saisissez un port entre 1024 et 65535 (hors 7443 et 17581).\n\
Mes appareils\n\
Recherche d’autres Mac…\n\
Aucun autre appareil\n\
Ouvrez {app} sur un autre Mac ou scannez le QR code ci-dessus.\n\
Contrôle ce Mac\n\
En ligne\n\
Hors ligne\n\
Connecter\n\
Connecté\n\
Afficher\n\
Déverrouillage distant\n\
Autoriser la saisie du mot de passe sur l’écran verrouillé\n\
Ouvrir au démarrage\n\
Téléchargement v{version}… {pct}%\n\
Vérification…\n\
Installation et redémarrage…\n\
À jour\n\
{app} {version} est la dernière version disponible.\n\
OK\n\
Copier pour l’IA\n\
Copié · Coller dans l’IA\n\
Réveiller\n\
Paquet d’éveil envoyé via {host}\n\
Aucun relais LAN\n\
Échec du réveil\n\
à l’instant\n\
il y a {n} min\n\
il y a {n} h\n\
il y a {n} j",
    ),
    (
        "es",
        "\
{app} · Local\n\
{app} · {count} conectado(s)\n\
Buscando equipos…\n\
No hay otros equipos {app} en línea\n\
{name} · Controlando este Mac\n\
{name} · No disponible\n\
Abrir {app}…\n\
Conectar a Tailscale\n\
Buscar actualizaciones…\n\
Actualización disponible (v{version})…\n\
Salir de {app}\n\
{count} conectado(s)\n\
Listo\n\
Configuración\n\
Sin conexión\n\
Se requieren permisos de macOS\n\
Grabación de pantalla\n\
Ver la pantalla de este Mac\n\
Accesibilidad\n\
Controlar ratón y teclado\n\
Permitir\n\
Permitido\n\
Compartir este Mac\n\
Escanea con tu teléfono o copia el enlace\n\
Conectando a Tailscale…\n\
Copiado\n\
Copiar enlace\n\
Activa los certificados HTTPS en la consola de Tailscale\n\
Abrir consola\n\
Red directa\n\
Todas las interfaces activas · elige una dirección\n\
Permitir también Wi-Fi, EasyTier, NetBird o WireGuard\n\
Restablecer token y cerrar sesiones activas\n\
Haz clic para cambiar el puerto\n\
Puerto de red directa\n\
Aplicar\n\
1024-65535 (excepto 7443 y 17581)\n\
Introduce un puerto entre 1024 y 65535 (no 7443 ni 17581).\n\
Mis dispositivos\n\
Buscando otros Mac…\n\
Aún no hay otros dispositivos\n\
Abre {app} en otro Mac o escanea el código QR de arriba con tu teléfono.\n\
Controlando este Mac\n\
En línea\n\
Sin conexión\n\
Conectar\n\
Conectado\n\
Mostrar\n\
Desbloqueo remoto\n\
Permitir escribir la contraseña en la pantalla bloqueada de macOS\n\
Iniciar al encender\n\
Descargando v{version}… {pct}%\n\
Verificando actualización…\n\
Instalando y reiniciando…\n\
Estás al día\n\
{app} {version} es la versión más reciente.\n\
Aceptar\n\
Copiar para IA\n\
Copiado · Pegar en IA\n\
Despertar\n\
Paquete de activación enviado mediante {host}\n\
Sin relé LAN\n\
Error al despertar\n\
ahora mismo\n\
hace {n} min\n\
hace {n} h\n\
hace {n} d",
    ),
    (
        "pt",
        "\
{app} · Local\n\
{app} · {count} conectado(s)\n\
Procurando computadores…\n\
Nenhum outro computador {app} online\n\
{name} · Controlando este Mac\n\
{name} · Indisponível\n\
Abrir {app}…\n\
Conectar ao Tailscale\n\
Verificar atualizações…\n\
Atualização disponível (v{version})…\n\
Sair do {app}\n\
{count} conectado(s)\n\
Pronto\n\
Configurar\n\
Offline\n\
Permissões do macOS necessárias\n\
Gravação de Tela\n\
Ver a tela deste Mac\n\
Acessibilidade\n\
Controlar mouse e teclado\n\
Permitir\n\
Permitido\n\
Compartilhar este Mac\n\
Escaneie com seu celular ou copie o link\n\
Conectando ao Tailscale…\n\
Copiado\n\
Copiar link\n\
Ative os certificados HTTPS no console do Tailscale\n\
Abrir console\n\
Rede direta\n\
Todas as interfaces ativas · escolha um endereço\n\
Permitir também Wi-Fi, EasyTier, NetBird ou WireGuard\n\
Redefinir token de acesso e desconectar navegadores\n\
Clique para alterar a porta\n\
Porta de rede direta\n\
Aplicar\n\
1024-65535 (exceto 7443 e 17581)\n\
Digite uma porta entre 1024 e 65535 (não 7443 nem 17581).\n\
Meus dispositivos\n\
Procurando seus outros Macs…\n\
Nenhum outro dispositivo ainda\n\
Abra o {app} em outro Mac para conectar com um clique, ou escaneie o código QR acima.\n\
Controlando este Mac\n\
Online\n\
Offline\n\
Conectar\n\
Conectado\n\
Mostrar\n\
Desbloqueio remoto\n\
Permitir digitar sua senha na tela bloqueada do macOS\n\
Iniciar com o sistema\n\
Baixando v{version}… {pct}%\n\
Verificando atualização…\n\
Instalando e reiniciando…\n\
Você está atualizado\n\
{app} {version} já é a versão mais recente.\n\
OK\n\
Copiar para IA\n\
Copiado · Colar na IA\n\
Acordar\n\
Pacote de ativação enviado via {host}\n\
Sem relé LAN\n\
Falha ao acordar\n\
agora\n\
há {n} min\n\
há {n} h\n\
há {n} d",
    ),
];
