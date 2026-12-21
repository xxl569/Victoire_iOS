//! 文本解码、1,023 对 UIF 简体置换与控制码解析模块
//!
//! 实证规范：
//! - 原盘脚本文本采用 CP932（Shift-JIS）字节流 + `uif_config.json` 中 1,023 对生僻日文汉字→简体字置换表；
//! - 本模块内置全部 1,023 对置换表，彻底脱离 Windows 专有 `winmm.dll` 钩子；
//! - 预留 `LanguageMode` 双语路由位：简体中文版启用 UIF 置换，若未来补充日文原版 `lcsebody1` 可零改动切至 `Japanese` 直出日文；
//! - 支持 LCSE ver1.0 全部控制码：`\x01`（换行）、`\x02`（等待点击）、`\x03`（清屏）、`\x04 + u32`（整数变量 `I[idx]` 内插，如 `No:{I[4]}要保存吗？`）。

use std::collections::HashMap;
use std::sync::OnceLock;

use encoding_rs::SHIFT_JIS;
use serde::{Deserialize, Serialize};

/// 原盘 `uif_config.json` 源字符表（1,023 个字符）
pub const UIF_SOURCE_CHARS: &str = "爾軽揺頭閃爍詭異開義邁離儲櫃許為髪圧歩齡鰮麼閣請這間謝鼡凜試過給純潔種薬簡動強紐緩時問結龜確実順還東樣貝倫覚応終興説獲処復鉤瑤們擺懐齣語調傾訴夥則諒対進責難総軍該話満経縦際敗閑職縮鶺縁槇戰現陰遙貼脳労遺縛塊題務長挙両堯圖暫帯質負談詫絶臉貴詞栄幇勢層艦隊揮維毀豐聯謀員駕銀雖錯聞輝連見僅顕讓誤導襍鰡視齒継続習慣毎変換鹹雑領計煩諷転関齧謂観闊論倣顧厭態釈驚訝伝喩塩緒喪賽剛紅飛門橋側擁認鎬単廃協議約勝師傷審飾懾歓邊別緊滾紹預絲詢鋭蕩誰艙嘆須険慮評擾親鼕較級験悪奨賓茲階綽皺殺線麗記場裝績衆銘絵簾鷽討蠏囲書達圓鏡痩嘸蘭糾厳優帥憂運営尋専権養鉋鈴響謡紀頼適資楽藝術羅査馬鴃奪釘姪諾麥劃識憤鰰碼監鶫塢撹遠臨懸県絞黌侶熱鐔筴鞁滲嗚靉紋貪鶇顔劇顫蕋奮撃極拡張痙攣躍顳靜練穢軟臓脹賞戯積聳貫宮頂瘋釁纏繞細亀徹淨渾濁軣鮮艶獸躪陣飄噴蔘闢隠堅潤龍漸潰並濃蹠設轢愛呑虧暢錚輪―櫓罰憫鶯狢悶鶏歯麭懇組織鈍襲鵞寛暈撲銛麌縫勁鯲聡脇鵤鮓槍園備厖鼇騰鼈鰕飢餓蒼哢撫湊閉嚇詐鯔訓燦爛夾裃鍜護歴弾鋼喚饒鎹電驗覩鷏顛標類嬌華焼唖鳴檸魚駆減頃膚風鰐憊褻謹鷆鈑執朧産悩漲繃鞴誠瑩駁鰤創鷁繊雜報鈕鵐鬧輙辯逓霊驕鵺頬鰈鐘虜渉喬鱶鰌鎮鉄霑汚環講皷訊斉髱搾規誇鄰渇厠渦晩蛯躱陽団吶鑒婦貨濶珎蘰駲垰違嘔鰛鐇嘗猟嘩罵検贖鷄値諸妬閲読擠帰敵轟鵙鮨鮗陳紙盤統証飽熾鮠釿馼鰾鱚選擇廚翹鍛煉頸荅躰滅濺巓掲腫麩錮綫淪揚顆洶蝨渋鑿紛緤鏈輸闖費節鎖筆鮭偽鶲攅畢額蘊閧鳧鶸頓參鵈闍篭髢隣鈎掃駛腸縅獄鳰撓鯣鍵迚懲蘆膠膩朶損釐醫謔綻誘溝酘苺亜遅銜瞞嶺鴒諍钁饐焔鱆襠牆鑞縺蠑靭偸錢澤鋺戸鬨魯蠎寵塗掟貞鐚竜騙漿剰鑢嘖痺墾業蓮祕賺輳釣壷鈩顯鱇囂鹽買憶鋒茣餔犠賎輩鰊測寧聾梶烱膓採窺鐙衵蝕鞆納獰繼療茖騎霧蘇曖鰻餌髣撈髮渙擱嘯狽窩筥揀膰売錻舗庁摂剤誦匯漣釖頚賜驛黨罷勧鮴譏緑凍賛録諜竪鰆鑑糘漢鳥懶鰒喞娯駐誕羃蝋燭歳麁鞨鬪綿貶紳齢爺聖頗綜畳銷窪濳濫撥鉗頑編穏瑣災蟻済懃鰺澆詛襌禿驟髞粃鯆鈬賦遜紗誹謗倆鬥綢謬賭籌豬漬顏荵浹齋謐譜獎鏥歛針項牽縄矯塁閘樹躾誡駝飲貭嚶顎貧證艱鍠懣補觧發掻餽顱譴嬰郷蹤構頻顴鞐車蔔絡艨儂廏輔崗餅讌斬偉豼僊唄鱗點競諂臥颯崙桜貍覧鑰糞儀軌債倶遷訥賻媽險殻償勲摯訪錦贏隴騒燉栲尢慶鑁鈞嫻絢飃鵲鮟瀉馴墜謙衛擲贐隨灘搶詳梱濘啓綴轆粛筬蕚鎧慚獵傘攬幟襯袙飼橢馳嗇竄雛鳫載帳廂擣鑚韆陸嚢齶鍄碩皰辮椦藍臍羇蘿叢邏蹣鴨凱鴉粧苙鵁莊庫醤噸蝦矚汳島傭瀏郵涜刪欽諧僂獅戉撻嫺飆錣鐐錘釟飯蝿蹌頽訟鞏饋匱煥簽阯魘緋鰄鉐輯諱絨嵜瑪芻銭阨";

/// 原盘 `uif_config.json` 目标简体字符表（1,023 个字符）
pub const UIF_TARGET_CHARS: &str = "尔轻摇头闪烁诡异开义迈离储柜许为发压步办喔么阁请这间谢您你试过给纯洁种药简动强扭缓时问结吗确实顺还东样贝伦觉应终兴说获处复够她们摆怀沉语调倾诉伙则谅对进责难总军该话满经纵际败闲职缩嗯缘吧战现阴呢贴脑劳遗缚块题务长举两啊图暂带质负谈诧绝脸贵词荣帮势层舰队挥维毁丰联谋员驾银虽错闻辉连见仅显让误导嘀咕视份继续习惯每变换嘿杂领计烦讽转关哪谓观阔论仿顾厌态释惊讶传喻盐绪丧赛刚红飞门桥侧拥认搞单废协议约胜师伤审饰慑欢边别紧滚绍预丝询锐荡谁舱叹须险虑评扰亲啦较级验恶奖宾兹阶绰皱杀线丽记场媲绩众铭绘帘哼讨犷围书达圆镜瘦呒兰纠严优帅忧运营寻专权养跑铃响谣纪赖适资乐艺术罗查马愣夺钉侄诺丫划识愤糕码监喂坞搅远临悬县绞妮侣热呃呲舔渗呜呸纹贪嘻颜剧颤咿奋击极扩张痉挛跃噢噗练秽软脏胀赏戏积耸贯宫顶疯衅缠绕细龟彻净浑浊嗨鲜艳兽躏阵飘喷嘭呛隐坚润咙渐溃拼浓搐设啰爱吞亏畅挣轮—噜罚悯哎诶闷鸡齿碰恳组织钝袭撑宽晕扑哧挡缝劲咪聪胁唉眯枪园备庞厉腾桌塌饥饿苍咔抚凑闭吓眨咦训灿烂夹卡钮护历弹钢唤饶铐电嘟囔丢颠标类娇华烧哑鸣拧鱼驱减顷肤风鳄惫亵谨瞪扳执胧产恼涨绷瘾诚莹驳哟创裤纤唬报纽吵闹拴辩递灵骄盯颊砰钟虏涉瞧嚷嗓镇铁玷污环讲懂讯齐烫榨规垮另渴厕涡晚嗬躲阳团呐漩妇货肮撸喏咧髋违呕耍糙尝猎哗骂检赎踢值诸妒阅读挤归敌轰扔垃圾陈纸盘统证饱炽啪嗒眶尴尬选择缇翘锻炼嚎唰坝灭溅巅揭肿傻锢饪沦扬颗汹哒涩凿纷咣链输闯费节锁笔鲑伪摔攒毕额蕴憋谎扯顿掺盼拽笼嗡邻钩扫驶肠耷狱砸挠胳键睽惩坍胶腻朵损疙瘩谑绽诱沟缰呦亚迟衔瞒岭脖睁氧瞄焰绑裆墙邋遢抠韧偷瞟泽蹭户吱鲁剐宠涂洇贞唷龙骗浆嗞叽啧痹啃业莲哔赚揍钓壶哆嗦甩嚣拖买忆锋獠阱牺贱辈趟测宁聋呯啵糗踩窥蹬咻蚀瘫纳狞娆疗噼骑雾苏暧鳗饵筷捞咚痪搁啸狈窝嗝捡咂卖狰铺厅摄剂诵汇涟偎颈赐烘奶罢劝挪讥绿冻赞录谍竖啥鉴噙汉鸟懒磕唧娱驻诞剜蜡烛岁躺嘎桩绵贬绅龄爷圣颇综叠销挖唿滥拨钳顽编稳琐灾蚁济嘞账浇诅诩秃骤膛搡趴踱赋逊纱诽谤俩诈绸谬赌筹弈渍噩舀浃噘谧谱嘈抿敛针项牵绳矫垒闸树啐诫驼饮嗖嘤颚贫惬艰嗳懑补撬颌搔捂颅谴婴乡彤构频颧掐车臊络噶哝嘬辅岗饼嚓斩伟漪呔呗鳞爸竞谄卧飒哞樱洼览钥粪仪轨债俱迁讷汩妈盔壳偿勋挚访锦赢拢骚炖烤鱿庆婊钧娴绚蹦鹊氨泻驯坠谦卫掷妩跺滩抢详捆泞启缀辘肃嘁阂铠惭锉伞拦帜衬帕饲椭驰啬窜雏玫载帐厢捣钻妞陆囊腭喳硕哐辫屌蓝脐挲萝丛逻蹒鸭凯鸦妆噔咖螃库酱吨虾瞩嗵岛佣浏邮渎删钦谐搂狮跹挞瓿飙桨镣锤扒饭蝇跄颓讼巩馈匮焕签屉魇绯棵刁辑讳绒酡玛刍钱铲";

/// 语种解码路由（预留未来挂载原版日文封包的零改动热切扩展位）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LanguageMode {
    /// 纯净简体中文版（启用 CP932 + 1,023 对 UIF 字符置换）
    #[default]
    SimplifiedChinese,
    /// 原版日文预留路由（跳过 UIF 置换，直出日文 UTF-8）
    Japanese,
}

/// 延迟初始化的 1,023 对置换哈希表
fn uif_map() -> &'static HashMap<char, char> {
    static MAP: OnceLock<HashMap<char, char>> = OnceLock::new();
    MAP.get_or_init(|| {
        debug_assert_eq!(
            UIF_SOURCE_CHARS.chars().count(),
            UIF_TARGET_CHARS.chars().count(),
            "UIF 源/目标置换字符数必须严格相等"
        );
        UIF_SOURCE_CHARS
            .chars()
            .zip(UIF_TARGET_CHARS.chars())
            .collect()
    })
}

/// 对已解码的 UTF-8 文本按语种路由执行 UIF 置换
pub fn apply_language_routing(text: &str, mode: LanguageMode) -> String {
    match mode {
        LanguageMode::Japanese => text.to_string(),
        LanguageMode::SimplifiedChinese => {
            let map = uif_map();
            text.chars()
                .map(|c| map.get(&c).copied().unwrap_or(c))
                .collect()
        }
    }
}

/// 将原始 CP932 字节片段（不含变量插值控制码）解码为目标语种 UTF-8
pub fn decode_cp932_plain(raw: &[u8], mode: LanguageMode) -> String {
    // 去掉尾部 NUL 填充
    let trimmed = match raw.iter().position(|&b| b == 0) {
        Some(pos) => &raw[..pos],
        None => raw,
    };
    let (cow, _, _) = SHIFT_JIS.decode(trimmed);
    apply_language_routing(&cow, mode)
}

/// 解析后的 LCSE 控制码与文本结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMessage {
    /// 最终渲染文本（`\x01` 已转为 `\n`，`\x04` 已完成整数插值）
    pub text: String,
    /// 是否包含 `\x02`（等待玩家点击翻页）
    pub wait_click: bool,
    /// 是否包含 `\x03`（翻页后/展示前清屏）
    pub clear_screen: bool,
}

impl ParsedMessage {
    /// 是否包含非空白可见文字（用于过滤纯 `\n`/`[C]` 占位，避免污染履历）
    pub fn has_visible_text(&self) -> bool {
        self.text.chars().any(|c| !c.is_whitespace())
    }
}

/// 解析带 LCSE 控制码与变量内插（`\x01` 换行、`\x02` 等点、`\x03` 清屏、`\x04` `I[idx]`、`\x06` `COM[idx]`）的原始字节串
///
/// 关键实现：必须在 CP932 解码之前在字节层切分 `< 0x20` 控制码与 5 字节 `\x04 + u32_le`，
/// 避免小端 32 位整数索引中的字节被误当成 Shift-JIS 字符。
pub fn decode_script_message<FI, FC>(
    raw: &[u8],
    mode: LanguageMode,
    mut lookup_int: FI,
    mut lookup_com: FC,
) -> ParsedMessage
where
    FI: FnMut(usize) -> i32,
    FC: FnMut(usize) -> i32,
{
    // 剥离尾部 NUL（注意不能用 position(0) 截断，因为 `\x04 + u32_le` 的 4 字节索引必然包含 0x00！）
    let mut end = raw.len();
    while end > 0 && raw[end - 1] == 0 {
        end -= 1;
    }
    // 保护：如果最后一个控制码恰好是 \x04/\x05/\x06 且其 4 字节索引高字节是 0x00 被剥离，最多回补到 raw.len()
    // 因此直接扫描到完整 raw，遇到孤立 0x00（非变量索引内部）才停止。
    let _ = end;

    let mut out = String::new();
    let mut wait_click = false;
    let mut clear_screen = false;
    let mut text_chunk = Vec::new();

    let flush_chunk = |chunk: &mut Vec<u8>, out: &mut String| {
        if !chunk.is_empty() {
            let (cow, _, _) = SHIFT_JIS.decode(chunk);
            out.push_str(&apply_language_routing(&cow, mode));
            chunk.clear();
        }
    };

    let mut i = 0usize;
    while i < raw.len() {
        let b = raw[i];
        match b {
            0x00 => {
                // 字符串结束 NUL
                break;
            }
            0x01 => {
                flush_chunk(&mut text_chunk, &mut out);
                out.push('\n');
                i += 1;
            }
            0x02 => {
                flush_chunk(&mut text_chunk, &mut out);
                wait_click = true;
                i += 1;
            }
            0x03 => {
                flush_chunk(&mut text_chunk, &mut out);
                clear_screen = true;
                i += 1;
            }
            0x04 if i + 5 <= raw.len() => {
                flush_chunk(&mut text_chunk, &mut out);
                let idx = u32::from_le_bytes([raw[i + 1], raw[i + 2], raw[i + 3], raw[i + 4]])
                    as usize;
                out.push_str(&lookup_int(idx).to_string());
                i += 5;
            }
            0x06 if i + 5 <= raw.len() => {
                flush_chunk(&mut text_chunk, &mut out);
                let idx = u32::from_le_bytes([raw[i + 1], raw[i + 2], raw[i + 3], raw[i + 4]])
                    as usize;
                out.push_str(&lookup_com(idx).to_string());
                i += 5;
            }
            0x05 if i + 5 <= raw.len() => {
                // 预留字符串变量插值（本游戏 NECEMEM n_str=0）
                flush_chunk(&mut text_chunk, &mut out);
                i += 5;
            }
            _ => {
                // Shift-JIS 先导字节（0x81..=0x9F, 0xE0..=0xFC）整体拷贝两字节，绝不误拆
                if matches!(b, 0x81..=0x9F | 0xE0..=0xFC) && i + 1 < raw.len() {
                    text_chunk.push(b);
                    text_chunk.push(raw[i + 1]);
                    i += 2;
                } else {
                    text_chunk.push(b);
                    i += 1;
                }
            }
        }
    }
    flush_chunk(&mut text_chunk, &mut out);

    ParsedMessage {
        text: out,
        wait_click,
        clear_screen,
    }
}

/// 清理选择支/弹窗字符串尾部原盘用于对齐的半角填充空格
pub fn trim_choice_text(text: &str) -> String {
    text.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uif_table_has_exact_1023_pairs() {
        assert_eq!(UIF_SOURCE_CHARS.chars().count(), 1023);
        assert_eq!(UIF_TARGET_CHARS.chars().count(), 1023);
        assert_eq!(uif_map().len(), 1023);
    }

    #[test]
    fn decode_control_codes_and_int_interpolation() {
        // 构造 "No:" + \x04 + u32(4) + \x01 + "OK" + \x02 + \x03 + \x00
        let mut raw = Vec::new();
        raw.extend_from_slice(b"No:");
        raw.push(0x04);
        raw.extend_from_slice(&4u32.to_le_bytes());
        raw.push(0x01);
        raw.extend_from_slice(b"OK");
        raw.push(0x02);
        raw.push(0x03);
        raw.push(0x00);

        let parsed = decode_script_message(
            &raw,
            LanguageMode::SimplifiedChinese,
            |idx| if idx == 4 { 42 } else { 0 },
            |_| 0,
        );
        assert_eq!(parsed.text, "No:42\nOK");
        assert!(parsed.wait_click);
        assert!(parsed.clear_screen);
        assert!(parsed.has_visible_text());
    }

    #[test]
    fn language_routing_switches_uif_substitution() {
        let sample = "機動娼艦";
        let zh = apply_language_routing(sample, LanguageMode::SimplifiedChinese);
        let jp = apply_language_routing(sample, LanguageMode::Japanese);
        assert_eq!(zh, "機动娼舰"); // 動->动, 艦->舰 在 1023 置换表内
        assert_eq!(jp, "機動娼艦");
    }
}
