//! Turns raw Whisper segments into clean, timestamped sentences and tokens.

use crate::session::Segment;
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;
use unicode_segmentation::UnicodeSegmentation;

/// A silence this long ends a sentence even without punctuation.
const SENTENCE_GAP: f64 = 2.5;
/// Whisper sometimes stops punctuating. Past this length, segment boundaries end sentences.
const RUN_ON_WORDS: usize = 45;

#[derive(Debug, Clone, PartialEq)]
pub struct Sentence {
    pub start: f64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token<'a> {
    pub surface: &'a str,
    /// Lowercased, with plurals folded, so "Queues" and "queue" count as one term.
    pub key: String,
    pub is_stopword: bool,
    /// Only whitespace separates this token from the one before it.
    pub follows_previous: bool,
}

/// Removes `[MUSIC]`-style artifacts and repetition loops.
pub fn clean(text: &str) -> String {
    static ARTIFACT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?ix) [\[(*] [^\])*]{0,40}
              \b(?:blank_audio|music|applause|laughter|laughs|laughing|silence|inaudible|noise
                  |sighs|coughs?|coughing|clears\ throat|speaking\ in\ foreign\ language)\b
              [^\])*]{0,40} [\])*] | [♪♫]+ | >>",
        )
        .unwrap()
    });
    collapse_loops(&ARTIFACT.replace_all(text, " "))
}

/// "Speaker 1:" is no word that anybody said.
pub fn without_speaker(text: &str) -> &str {
    match text.strip_prefix("Speaker ").and_then(|t| t.split_once(": ")) {
        Some((number, rest)) if number.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => text,
    }
}

fn normalize(word: &str) -> String {
    word.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Reduces a phrase repeated back to back to a single copy.
fn collapse_loops(text: &str) -> String {
    let mut words: Vec<(&str, String)> =
        text.split_whitespace().map(|w| (w, normalize(w))).collect();
    for n in 1..=10 {
        // People do say "very, very, very". Four in a row is a decoder loop.
        let limit = if n == 1 { 4 } else { 3 };
        let mut out = Vec::with_capacity(words.len());
        let mut i = 0;
        while i < words.len() {
            let same = |r: usize| {
                let next = i + r * n;
                next + n <= words.len() && (0..n).all(|k| words[i + k].1 == words[next + k].1)
            };
            let reps = (1..).take_while(|&r| same(r)).count() + 1;
            if reps >= limit {
                // Keep the last copy, which carries the closing punctuation.
                out.extend_from_slice(&words[i + (reps - 1) * n..i + reps * n]);
                i += reps * n;
            } else {
                out.push(words[i].clone());
                i += 1;
            }
        }
        words = out;
    }
    words.iter().map(|w| w.0).collect::<Vec<_>>().join(" ")
}

/// Joins cleaned segments and splits them into sentences, dropping known hallucinations.
pub fn sentences(segments: &[Segment]) -> Vec<Sentence> {
    let mut out = Vec::new();
    let mut run = Run::default();
    let mut previous_end = 0.0;
    for seg in segments {
        let run_on = run.text.rsplit(['.', '?', '!']).next().unwrap_or("");
        if seg.start - previous_end > SENTENCE_GAP
            || run_on.split_whitespace().count() > RUN_ON_WORDS
        {
            run.split_into(&mut out);
        }
        run.push(seg);
        previous_end = seg.end;
    }
    run.split_into(&mut out);

    out.retain(|s| !is_hallucination(&s.text));
    out.dedup_by(|b, a| normalize(&a.text) == normalize(&b.text));
    out
}

/// Text of consecutive segments, with enough bookkeeping to time any position in it.
#[derive(Default)]
struct Run {
    text: String,
    /// Offset, length, start and end of each segment.
    marks: Vec<(usize, usize, f64, f64)>,
}

impl Run {
    fn push(&mut self, seg: &Segment) {
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        self.marks.push((self.text.len(), seg.text.len().max(1), seg.start, seg.end));
        self.text.push_str(&seg.text);
    }

    fn time_at(&self, offset: usize) -> f64 {
        let i = self.marks.partition_point(|m| m.0 <= offset).max(1) - 1;
        let (at, len, start, end) = self.marks[i];
        start + (end - start) * ((offset - at) as f64 / len as f64).min(1.0)
    }

    fn split_into(&mut self, out: &mut Vec<Sentence>) {
        let mut from = 0;
        let mut to = 0;
        for piece in self.text.split_sentence_bounds() {
            to += piece.len();
            if to < self.text.len() && ends_with_abbreviation(&self.text[from..to]) {
                continue;
            }
            let text = self.text[from..to].trim();
            if !text.is_empty() {
                out.push(Sentence { start: self.time_at(from), text: text.to_owned() });
            }
            from = to;
        }
        *self = Self::default();
    }
}

fn ends_with_abbreviation(text: &str) -> bool {
    let last = text.split_whitespace().next_back().unwrap_or("").to_lowercase();
    matches!(
        last.trim_start_matches('('),
        "dr." | "mr." | "mrs." | "ms." | "prof." | "vs." | "e.g." | "i.e." | "fig." | "no." | "st."
    )
}

/// Phrases Whisper invents over silence and music.
fn is_hallucination(sentence: &str) -> bool {
    matches!(
        normalize(sentence).as_str(),
        "" | "you" | "thankyou" | "thanksforwatching" | "thankyouforwatching" | "bye"
            | "pleasesubscribe" | "thankyouverymuch"
    )
}

/// `hinglish` also treats romanised Hindi function words as stopwords.
pub fn tokens(text: &str, hinglish: bool) -> Vec<Token<'_>> {
    // Keeps technical spellings whole: O(log n), B-Tree, C++, TCP/IP, Node.js.
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\bO\([^()]{1,20}\)|\p{L}[\p{L}\p{M}\p{N}+#]*(?:[-'’./][\p{L}\p{M}\p{N}]+)*",
        )
        .unwrap()
    });
    let mut previous_end = 0;
    TOKEN
        .find_iter(text)
        .map(|m| {
            let surface = m.as_str();
            let key = key(surface);
            let gap = &text[previous_end..m.start()];
            let follows_previous =
                previous_end > 0 && !gap.is_empty() && gap.chars().all(char::is_whitespace);
            previous_end = m.end();
            let is_stopword = STOPWORDS.contains(key.as_str())
                || hinglish && HINGLISH_STOPWORDS.contains(key.as_str());
            Token { surface, is_stopword, key, follows_previous }
        })
        .collect()
}

fn key(surface: &str) -> String {
    let lower = surface.to_lowercase();
    // "don't" becomes "don" and "it's" becomes "it", both of which are stopwords.
    let word = lower.split(['\'', '’']).next().unwrap_or(&lower);
    let is_plural = word.len() > 3
        && word.ends_with('s')
        && !["ss", "us", "is", "as", "os"].iter().any(|e| word.ends_with(e));
    let singular = match word.strip_suffix("ies") {
        Some(stem) if stem.len() > 1 => return format!("{stem}y"),
        _ if is_plural => &word[..word.len() - 1],
        _ => word,
    };
    singular.to_owned()
}

/// True when a noticeable share of the words are Hindi ones that English does not have.
pub fn is_hinglish<'a>(texts: impl Iterator<Item = &'a str>) -> bool {
    const MARKERS: [&str; 30] = [
        "hai", "hain", "ka", "ki", "ke", "ko", "mein", "aur", "nahin", "nahi", "kya", "yah", "yeh",
        "vah", "woh", "kar", "karte", "hota", "hote", "liye", "lie", "kuchh", "isko", "aap",
        "par", "se", "ham", "hamen", "karen", "ek",
    ];
    let mut words = 0;
    let mut hindi = 0;
    for word in texts.flat_map(str::split_whitespace) {
        words += 1;
        hindi += usize::from(MARKERS.contains(&normalize(word).as_str()));
    }
    hindi * 100 > words * 3
}

/// Function words plus the filler of spoken lectures. Stored in the same form as `key`.
static STOPWORDS: LazyLock<HashSet<String>> = LazyLock::new(|| {
    "a about above across actually after again against ago ahead all almost alone along already \
     also although always am among an and another any anybody anyone anything anyway are aren \
     around as ask at away back basically be became because become been before behind being below \
     between big both bunch but by bye call called came can cannot case certain clear come comes \
     coming could couldn course day definitely did didn different do does doesn doing don done \
     down during each easily easy either else end enough especially essentially etc even ever \
     every everybody everyone everything exactly example fact far feel few find fine first five \
     for four from further gave get gets getting give given gives go goes going gone gonna good \
     got gotta great guy had hadn happen happens hard has hasn have haven having he hello help \
     her here hers herself hey hi him himself his hope how however i idea if imagine important \
     in inside instead into is isn it its itself just keep kept kind knew know known knows last \
     later least left less let like likely literally little long look looked looking looks lot \
     made mainly make makes making many matter may maybe me mean means might mind mine moment \
     more most mostly move much must my myself name need needs never new next nice no nobody \
     none nor not nothing notice now of off often oh ok okay old on once one only onto or other \
     others otherwise ought our ours out over own part particular people perhaps person piece \
     place please point possible pretty probably problem put question quick quickly quite rather \
     re ready real really reason remember right run said same saw say saying says second section \
     see seen sense set shall she should shouldn show shown side similar simple simply since so \
     some somebody someone something sometimes somewhere soon sort start started still stop \
     stuff such suppose sure take taken takes taking talk talked talking tell ten than thank \
     thanks that the their theirs them themselves then there therefore these they thing think \
     thinking third this those though thought three through thus time to today together told \
     tomorrow too took top totally toward towards tried try trying turn two type um uh under \
     understand understanding unless until up upon us use used useful user uses using usually ve \
     versus very via video wait want wanted wants was wasn watch watching way we welcome well \
     went were weren what whatever when whenever where whereas whether which while who whoever \
     whole whom whose why will wish with within without won wonder word work working works would \
     wouldn wrong yeah year yes yesterday yet you your yours yourself zero ll lecture lesson \
     interview exam summary takeaway gotcha defined refer refers stands frequently asked bottom"
        .split_whitespace()
        .flat_map(|w| [w.to_owned(), key(w)])
        .collect()
});

/// Romanised Hindi function words and lecture filler, in the spellings the model produces.
static HINGLISH_STOPWORDS: LazyLock<HashSet<String>> = LazyLock::new(|| {
    "aa aae aaega aage aaj aap aapka aapke aapki aapko aapne aapse aata aati aate aaya ab abhi \
     achchha accha achha adhik agar aise aisa aisi alag andar apna apne apni aur baad baar baare \
     baat bahut bana banaa banaana banaate banaaya bare bas bata bataata bataate bataaya batata \
     beech bhee bhi bilkul bina bol bola bolte bolna chahie chaahie chahiye chaahiye chal chala \
     chalate chale chalie chalna chalo chalta chalte chalti chuke chuka de dega dekh dekha dekhate \
     dekhe dekhen dekhenge dekhie dekho dekhna dekhte dena denge dete deta deti dhyaan di dia diya \
     die do dobara dono donon doosra doosre dusra dusre ek ekdam fir gae gaee gai gaya gayi gaye ha \
     haan hai hain ham hamaara hamaare hamaari hamare hamari hamen hamesha hamne har hi ho hoga \
     hoge hogi hokar hon hona hone honge hota hotee hote hoti hua hue hui hum humne in inka inke \
     inko inmen inhen ine is isaka isake isaki iska iske iski isko isliye islie ismein isme isne \
     isse itna itne ja jaa jaae jaata jaate jaati jaana jaane jab jabki jagah jahaan jahan jaise \
     jaisa jaisi jata jate jati jinhen jise jis jiska jiske jiski jismein jisme jo ka kaafi kaam \
     kabhi kaha kahaan kahan kahte kaise kaisa kaisi kar karan karana kare karega karen karenge \
     karke karie karna karne karo karta karte karti kaun ke kehte ki kie kis kisi kiska kitna kitne \
     kiya kiye ko koi kuch kuchh kya kyon kyonki kyu kyunki lag lagta lagte lagti le lekar lekin len \
     lena lenge lete leta lie liye lo log logon maan maane magar main mainne matlab men mein mera \
     mere meri mil milta milte milti mujhe na naam nahin nahi nahee ne neeche nikaal pahla pahle \
     pahli par pata pehla pehle pe phir poora poori pura raha rahe rahega rahenge rahi rakh rakhna \
     rakhte rakhen rahta rahte rahti roop sab sabhi sabse sahi sakta sakte sakti sake samajh samay \
     sath saath se shuru si sikhenge sirf sab ta tab tak tatha taraf tarah tarike teen teesra thaa \
     tha the thee thi theek thik thoda to toh tum tumhaara un unka unke unko unhen unhone upar \
     uparaant us usaka usake usaki uska uske uski usko usme usmein usne usse vaala vaale vaali vah \
     vahaan vahi ve vo wah wahi waala wala wale wali wo woh ya yaani yaad yah yahaan yahan yahi ye \
     yeh zaroor zyaada zyada ji beta bachchon bachcho dosto doston namaskaar namaste svaagat \
     swagat arth paribhaasha kahlaata upyog istemaal prakaar madhy filhaal"
        .split_whitespace()
        .flat_map(|w| [w.to_owned(), key(w)])
        .collect()
});

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start: f64, end: f64, text: &str) -> Segment {
        Segment { start, end, text: text.into() }
    }

    #[test]
    fn strips_artifacts_but_keeps_code_and_math() {
        assert_eq!(clean("[BLANK_AUDIO] So (upbeat music) hello ♪"), "So hello");
        assert_eq!(clean("arr[0] is O(n) and f(x) works"), "arr[0] is O(n) and f(x) works");
    }

    #[test]
    fn collapses_loops_only() {
        assert_eq!(clean("we go. We go. we go. We go."), "We go.");
        assert_eq!(clean("a b c a b c a b c done"), "a b c done");
        assert_eq!(clean("this is very, very, very fast"), "this is very, very, very fast");
    }

    #[test]
    fn sentences_span_segments_and_keep_time() {
        let s = sentences(&[
            seg(0.0, 4.0, "A hash table maps keys"),
            seg(4.0, 8.0, "to values. It is fast, e.g. Python uses one."),
            seg(8.0, 9.0, "Thank you."),
        ]);
        assert_eq!(s.len(), 2, "{s:?}");
        assert_eq!(s[0].text, "A hash table maps keys to values.");
        assert_eq!(s[0].start, 0.0);
        assert!((4.5..5.5).contains(&s[1].start), "{}", s[1].start);
    }

    #[test]
    fn unpunctuated_speech_is_still_split() {
        let segs: Vec<_> = (0..20)
            .map(|i| seg(i as f64, i as f64 + 1.0, &format!("ten plain words number {i} with no full stop anywhere")))
            .collect();
        assert!(sentences(&segs).len() >= 3);
        let gap = [seg(0.0, 1.0, "first idea"), seg(9.0, 10.0, "second idea")];
        assert_eq!(sentences(&gap).len(), 2);
    }

    #[test]
    fn tokens_keep_technical_spellings() {
        let t = tokens("The B-Trees don't need C++, just O(log n) over TCP/IP", false);
        let content: Vec<_> = t.iter().filter(|t| !t.is_stopword).map(|t| t.surface).collect();
        assert_eq!(content, ["B-Trees", "C++", "O(log n)", "TCP/IP"]);
        assert_eq!(t[1].key, "b-tree");
    }

    #[test]
    fn hinglish_is_detected_and_its_function_words_ignored() {
        let hinglish = "Stack ek linear data structure hai jismein last in first out hota hai.";
        assert!(is_hinglish([hinglish].into_iter()));
        let english = "A stack is a linear data structure, and the last item comes out first.";
        assert!(!is_hinglish([english].into_iter()));
        // One borrowed word does not make a lecture Hinglish, but a few in a technical sentence do.
        assert!(!is_hinglish([english, english, "Press the ka key now please."].into_iter()));
        assert!(is_hinglish(["Next slide par click area, text box, title par click"].into_iter()));
        let t = tokens(hinglish, true);
        let content: Vec<_> = t.iter().filter(|t| !t.is_stopword).map(|t| t.surface).collect();
        assert_eq!(content, ["Stack", "linear", "data", "structure"]);
    }
}
