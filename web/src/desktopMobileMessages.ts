import type { Language } from "./i18n";

const zh = {
  entry: "绑定手机", title: "绑定 WillDeep Mobile", enable: "生成配对码", disable: "关闭手机连接", close: "关闭",
  enabled: "手机连接已开启", connected: "已连接中继", phoneActive: "手机在线", inactive: "尚未开启手机连接", unavailable: "Runtime 未连接，当前状态未知",
  hint: "用你自己的手机扫码。配对码包含连接凭据，请勿分享截图。", loading: "正在读取连接状态…", failed: "手机连接操作失败",
};
const en: typeof zh = {
  entry: "Pair phone", title: "Pair WillDeep Mobile", enable: "Generate pairing code", disable: "Turn off mobile connection", close: "Close",
  enabled: "Mobile connection is on", connected: "Connected to relay", phoneActive: "Phone online", inactive: "Mobile connection is off", unavailable: "Runtime is disconnected; status is unknown",
  hint: "Scan with your own phone. The code contains a connection credential; do not share screenshots.", loading: "Loading connection status…", failed: "Mobile connection failed",
};
const ja: typeof zh = {
  entry: "スマホを接続", title: "WillDeep Mobile を接続", enable: "ペアリングコードを生成", disable: "スマホ接続をオフ", close: "閉じる",
  enabled: "スマホ接続はオン", connected: "中継に接続済み", phoneActive: "スマホはオンライン", inactive: "スマホ接続はオフ", unavailable: "Runtime に接続できず、状態を確認できません",
  hint: "自分のスマホで読み取ってください。接続認証情報が含まれるため、画面を共有しないでください。", loading: "接続状態を確認中…", failed: "スマホ接続に失敗しました",
};
export const desktopMobileText = (language: Language) => language === "zh-CN" ? zh : language === "ja" ? ja : en;
