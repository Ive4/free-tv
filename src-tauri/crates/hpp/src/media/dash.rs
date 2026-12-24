use super::{PluginError, Resource, Result, Session};
use quick_xml::{
    events::{BytesEnd, BytesStart, BytesText, Event},
    Reader, Writer,
};
use std::{collections::HashMap, sync::LazyLock};
use url::Url;

#[derive(Clone, PartialEq)]
pub(super) struct Template {
    fields: Vec<(String, Parameter)>,
}

#[derive(Clone, PartialEq)]
enum Parameter {
    Representation(String),
    Bandwidth(u64),
    Number,
}

impl Template {
    fn parse(address: &str, representation: &Element) -> Result<Self> {
        static TOKENS: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"\$([^$]*)\$").unwrap());
        let mut fields = Vec::new();
        let mut next = 0;
        for token in TOKENS.captures_iter(address) {
            let whole = token.get(0).unwrap();
            if address[next..whole.start()].contains('$') {
                return Err(PluginError::invalid("DASH 分段模板不完整"));
            }
            next = whole.end();
            let key = token.get(1).unwrap().as_str();
            let (name, pattern) = key
                .split_once('%')
                .map_or((key, None), |(name, format)| (name, Some(format)));
            if pattern.is_some_and(|p| {
                !p.strip_suffix('d').is_some_and(|width| {
                    width.len() <= 3 && width.bytes().all(|byte| byte.is_ascii_digit())
                })
            }) {
                return Err(PluginError::new(
                    "UNSUPPORTED",
                    "DASH 分段模板使用了不支持的数字格式",
                ));
            }
            let parameter = match name {
                "" if pattern.is_none() => continue,
                "RepresentationID" if pattern.is_none() => {
                    let id = representation
                        .attribute("id")
                        .filter(|id| {
                            !id.is_empty()
                                && id.len() <= 200
                                && id.bytes().all(|ch| {
                                    ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b'.')
                                })
                                && !matches!(*id, "." | "..")
                        })
                        .ok_or_else(|| PluginError::invalid("DASH Representation ID 无效"))?;
                    Parameter::Representation(id.to_owned())
                }
                "Bandwidth" => {
                    let bandwidth = representation
                        .attribute("bandwidth")
                        .and_then(|value| value.parse().ok())
                        .ok_or_else(|| {
                            PluginError::invalid("DASH Representation 缺少 bandwidth")
                        })?;
                    Parameter::Bandwidth(bandwidth)
                }
                "Number" | "Time" | "SubNumber" => Parameter::Number,
                _ => return Err(PluginError::new("UNSUPPORTED", "DASH 分段模板参数不受支持")),
            };
            if fields.len() >= 8 {
                return Err(PluginError::invalid("DASH 分段模板参数超限"));
            }
            if !fields
                .iter()
                .any(|(existing, _)| existing == whole.as_str())
            {
                fields.push((whole.as_str().to_owned(), parameter));
            }
        }
        if address[next..].contains('$') {
            return Err(PluginError::invalid("DASH 分段模板不完整"));
        }
        Ok(Self { fields })
    }

    fn locator(&self, base: &str) -> String {
        let mut value = base.to_owned();
        for (index, (token, _)) in self.fields.iter().enumerate() {
            value.push_str(&format!("&p{index}={token}"));
        }
        value
    }

    pub fn resolve(&self, address: &str, query: &HashMap<String, String>) -> Result<String> {
        let mut value = address.to_owned();
        for (index, (token, parameter)) in self.fields.iter().enumerate() {
            let arg = query
                .get(&format!("p{index}"))
                .ok_or_else(|| PluginError::invalid("DASH 分段缺少模板参数"))?;
            let number = (!arg.is_empty()
                && arg.len() <= 20
                && arg.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| arg.parse::<u64>().ok())
            .flatten();
            let allowed = match parameter {
                Parameter::Representation(id) => arg == id,
                Parameter::Bandwidth(bandwidth) => number == Some(*bandwidth),
                Parameter::Number => number.is_some(),
            };
            if !allowed {
                return Err(PluginError::invalid("DASH 分段参数不属于当前表示层"));
            }
            value = value.replace(token, arg);
        }
        Ok(value.replace("$$", "$"))
    }
}

#[derive(Clone)]
enum Node {
    Element(Element),
    Text(String),
}

#[derive(Clone)]
struct Element {
    name: String,
    attributes: Vec<(String, String)>,
    children: Vec<Node>,
}
impl Element {
    fn local_name(&self) -> &str {
        self.name.rsplit(':').next().unwrap()
    }

    fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find_map(|(key, value)| (name == key).then_some(value.as_str()))
    }

    fn text(&self) -> Result<String> {
        let mut text = String::new();
        for part in &self.children {
            match part {
                Node::Text(piece) => text.push_str(piece),
                Node::Element(_) => return Err(PluginError::invalid("DASH URL 节点包含子元素")),
            }
        }
        Ok(quick_xml::escape::unescape(text.trim())
            .map_err(xml_error)?
            .into_owned())
    }

    fn set_text(&mut self, text: &str) {
        self.children = vec![Node::Text(quick_xml::escape::escape(text).into_owned())];
    }
}

fn xml_error(_: impl std::fmt::Display) -> PluginError {
    PluginError::invalid("DASH 清单 XML 无效")
}

fn element(start: BytesStart<'_>) -> Result<Element> {
    let name = start.name().as_ref().to_owned();
    if matches!(
        name.rsplit(':').next(),
        Some("ContentProtection" | "ContentSteering" | "Metrics" | "Reporting")
    ) {
        return Err(PluginError::new(
            "UNSUPPORTED",
            "当前播放器不支持此 DASH 清单的保护、内容调度或外部上报",
        ));
    }
    let mut attributes = vec![];
    for attribute in start.attributes() {
        let attribute = attribute.map_err(xml_error)?;
        let key = attribute.key.as_ref().to_owned();
        if key == "xml:base" || key.starts_with("xlink:") || key.ends_with(":href") {
            return Err(PluginError::new(
                "UNSUPPORTED",
                "DASH 清单使用了外部 XML 引用",
            ));
        }
        attributes.push((
            key,
            attribute
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map_err(xml_error)?
                .into_owned(),
        ));
    }
    Ok(Element {
        name,
        attributes,
        children: vec![],
    })
}

fn parse(bytes: &[u8]) -> Result<Element> {
    let mut reader = Reader::from_reader(bytes);
    let mut stack: Vec<Element> = vec![];
    let mut root = None;
    let mut nodes = 0usize;
    loop {
        let event = reader.read_event().map_err(xml_error)?;
        let child = match event {
            Event::Start(start) => {
                nodes += 1;
                if stack.len() >= 48 || nodes > 30_000 {
                    return Err(PluginError::invalid("DASH 清单超出节点限制"));
                }
                stack.push(element(start)?);
                continue;
            }
            Event::Empty(start) => {
                nodes += 1;
                if nodes > 30_000 {
                    return Err(PluginError::invalid("DASH 清单超出节点限制"));
                }
                Node::Element(element(start)?)
            }
            Event::End(_) => Node::Element(
                stack
                    .pop()
                    .ok_or_else(|| PluginError::invalid("DASH XML 提前结束"))?,
            ),
            Event::Text(text) => Node::Text(text.as_ref().to_owned()),
            Event::GeneralRef(reference) => Node::Text(format!("&{};", reference.as_ref())),
            Event::CData(value) => {
                Node::Text(quick_xml::escape::escape(value.as_ref()).into_owned())
            }
            Event::DocType(_) => return Err(PluginError::invalid("DASH 清单不允许 DTD")),
            Event::Eof => break,
            _ => continue,
        };
        if let Some(parent) = stack.last_mut() {
            parent.children.push(child);
        } else if let Node::Element(element) = child {
            if root.replace(element).is_some() {
                return Err(PluginError::invalid("DASH 清单包含多个根节点"));
            }
        }
    }
    root.filter(|root| stack.is_empty() && root.local_name() == "MPD")
        .ok_or_else(|| PluginError::invalid("需要有效的 MPEG-DASH MPD"))
}

fn write_xml(element: &Element, writer: &mut Writer<Vec<u8>>) -> Result<()> {
    let mut head = BytesStart::new(&element.name);
    for (name, value) in &element.attributes {
        head.push_attribute((name.as_str(), value.as_str()));
    }
    writer.write_event(Event::Start(head)).map_err(xml_error)?;
    for child in &element.children {
        match child {
            Node::Element(child) => write_xml(child, writer)?,
            Node::Text(text) => writer
                .write_event(Event::Text(BytesText::from_escaped(text)))
                .map_err(xml_error)?,
        }
    }
    writer
        .write_event(Event::End(BytesEnd::new(&element.name)))
        .map_err(xml_error)?;
    Ok(())
}

struct Rewriter<'a> {
    session: &'a Session,
    source: &'a Resource,
    prefix: &'a str,
    adaptation_set_idx: usize,
    next_track_id: usize,
    indexed_entries: usize,
    registered_any: bool,
    saw_segment_base: bool,
}
impl Rewriter<'_> {
    fn parse_local_slot(local: &str) -> Option<usize> {
        local
            .split('?')
            .next()?
            .rsplit('/')
            .next()?
            .parse::<usize>()
            .ok()
    }

    fn parse_dash_range(raw: &str) -> Option<(u64, u64)> {
        let (start, end) = raw.trim().split_once('-')?;
        let start = start.parse::<u64>().ok()?;
        let end = end.parse::<u64>().ok()?;
        (start <= end).then_some((start, end))
    }

    fn register_segment_list(&mut self, segment: &Element, group_id: usize) {
        let remaining = PREFETCH_MAX_ENTRIES.saturating_sub(self.indexed_entries);
        if remaining == 0 {
            return;
        }
        let mut map_dep = None;
        let mut entries = Vec::new();
        for child in &segment.children {
            let Node::Element(el) = child else { continue };
            match el.local_name() {
                "Initialization" => {
                    if let Some(slot) = el.attribute("sourceURL").and_then(Self::parse_local_slot) {
                        let range = el.attribute("range").and_then(Self::parse_dash_range);
                        map_dep = Some(super::hls_prefetch::SegmentKey {
                            resource_idx: slot,
                            resolved_url: None,
                            range,
                        });
                    }
                }
                "SegmentURL" => {
                    if entries.len() >= remaining {
                        break;
                    }
                    if let Some(slot) = el.attribute("media").and_then(Self::parse_local_slot) {
                        let range = el.attribute("mediaRange").and_then(Self::parse_dash_range);
                        entries.push(super::hls_prefetch::HlsSegmentEntry {
                            key: super::hls_prefetch::SegmentKey {
                                resource_idx: slot,
                                resolved_url: None,
                                range,
                            },
                            key_dep: None,
                            map_dep: map_dep.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
        if !entries.is_empty() {
            let track_id = self.next_track_id;
            self.next_track_id += 1;
            self.indexed_entries += entries.len();
            self.registered_any = true;
            self.session.hls_prefetch.register_track(
                track_id,
                group_id,
                super::hls_prefetch::PrefetchTrackKind::Dash,
                entries,
            );
        }
    }

    fn register_segment_template(
        &mut self,
        orig_template: &Element,
        rewritten_template: &Element,
        base: &Url,
        representation: &Element,
        period_duration: Option<f64>,
        group_id: usize,
    ) {
        let remaining = PREFETCH_MAX_ENTRIES.saturating_sub(self.indexed_entries);
        if remaining == 0 {
            return;
        }
        let Some(orig_media_attr) = orig_template.attribute("media") else {
            return;
        };
        let Some(media_slot) = rewritten_template
            .attribute("media")
            .and_then(Self::parse_local_slot)
        else {
            return;
        };
        let Ok(orig_media_url) = base.join(orig_media_attr) else {
            return;
        };
        let orig_media = orig_media_url.as_str();
        if orig_media.contains("$SubNumber$") {
            return;
        }
        let Ok((start_number, origin, times, _)) =
            template_schedule(orig_template, period_duration, remaining)
        else {
            return;
        };
        if times.is_empty() {
            return;
        }
        let map_dep = (|| {
            let orig_init_attr = orig_template.attribute("initialization")?;
            let init_slot = rewritten_template
                .attribute("initialization")
                .and_then(Self::parse_local_slot)?;
            let orig_init_url = base.join(orig_init_attr).ok()?;
            let resolved = offline_address(
                orig_init_url.as_str(),
                representation,
                start_number,
                times.first().copied().unwrap_or(origin),
            )
            .ok()?;
            Some(super::hls_prefetch::SegmentKey {
                resource_idx: init_slot,
                resolved_url: Some(resolved),
                range: None,
            })
        })();
        let mut entries = Vec::with_capacity(times.len());
        for (idx, time) in times.into_iter().enumerate() {
            let Some(number) = start_number.checked_add(idx as u64) else {
                break;
            };
            let Ok(resolved) = offline_address(orig_media, representation, number, time) else {
                return;
            };
            entries.push(super::hls_prefetch::HlsSegmentEntry {
                key: super::hls_prefetch::SegmentKey {
                    resource_idx: media_slot,
                    resolved_url: Some(resolved),
                    range: None,
                },
                key_dep: None,
                map_dep: map_dep.clone(),
            });
        }
        if !entries.is_empty() {
            let track_id = self.next_track_id;
            self.next_track_id += 1;
            self.indexed_entries += entries.len();
            self.registered_any = true;
            self.session.hls_prefetch.register_track(
                track_id,
                group_id,
                super::hls_prefetch::PrefetchTrackKind::Dash,
                entries,
            );
        }
    }

    fn url(
        &self,
        base: &Url,
        raw: &str,
        kind: &str,
        representation: Option<&Element>,
    ) -> Result<String> {
        let target = base
            .join(raw)
            .map_err(|_| PluginError::invalid("DASH 子资源地址无效"))?;
        let network = &self.session.providers[&self.source.provider].0;
        network.target(target.as_str())?;
        let mut resource = self.source.clone();
        resource.kind = kind.into();
        resource.transforms = serde_json::Value::Null;
        resource.disk_cache = None;
        resource.dash_template = representation
            .map(|rep| Template::parse(target.as_str(), rep))
            .transpose()?;
        resource.url = target.into();
        let template = resource.dash_template.clone();
        let slot = self.session.register(resource)?;
        let local = format!("{}{slot}?v={}", self.prefix, self.session.version);
        Ok(template.map_or_else(|| local.clone(), |pattern| pattern.locator(&local)))
    }

    fn segment(&self, segment: &mut Element, base: &Url, representation: &Element) -> Result<()> {
        let is_template = segment.local_name() == "SegmentTemplate";
        for (key, value) in &mut segment.attributes {
            if is_template
                && matches!(
                    key.as_str(),
                    "media" | "initialization" | "index" | "bitstreamSwitching"
                )
            {
                *value = self.url(base, value, "segment", Some(representation))?;
            } else if matches!(key.as_str(), "media" | "index" | "sourceURL") {
                *value = self.url(base, value, "segment", None)?;
            }
        }
        for child in &mut segment.children {
            if let Node::Element(element) = child {
                self.segment(element, base, representation)?;
            }
        }
        Ok(())
    }

    fn node(
        &mut self,
        node: &mut Element,
        parent: &Url,
        inherited: Option<&Element>,
        period_duration: Option<f64>,
        group_id: usize,
        allow_prefetch: bool,
    ) -> Result<()> {
        let base = node
            .children
            .iter()
            .find_map(|child| match child {
                Node::Element(el) if el.local_name() == "BaseURL" => Some(el.text()),
                _ => None,
            })
            .transpose()?
            .map_or_else(
                || Ok(parent.clone()),
                |url| {
                    parent
                        .join(&url)
                        .map_err(|_| PluginError::invalid("DASH BaseURL 无效"))
                },
            )?;
        let current_group = if node.local_name() == "AdaptationSet" {
            self.adaptation_set_idx += 1;
            self.adaptation_set_idx
        } else {
            group_id
        };
        let period_duration = if node.local_name() == "Period" {
            duration_seconds(node.attribute("duration")).or_else(|| {
                period_duration.map(|seconds| {
                    seconds - duration_seconds(node.attribute("start")).unwrap_or(0.0)
                })
            })
        } else {
            period_duration
        };
        let mut declared = None;
        node.children.retain(|child| {
            if let Node::Element(el) = child {
                match el.local_name() {
                    "BaseURL" | "UTCTiming" | "PatchLocation" => return false,
                    "SegmentTemplate" | "SegmentList" | "SegmentBase" => {
                        if declared.is_none() {
                            declared = Some(el.clone());
                        }
                        return false;
                    }
                    _ => {}
                }
            }
            true
        });
        let mut segment = match (declared, inherited) {
            (Some(mut declared), Some(inherited))
                if declared.local_name() == inherited.local_name() =>
            {
                for (key, value) in &inherited.attributes {
                    if declared.attribute(key).is_none() {
                        declared.attributes.push((key.clone(), value.clone()));
                    }
                }
                for child in &inherited.children {
                    if let Node::Element(element) = child {
                        if !declared.children.iter().any(|current| matches!(current, Node::Element(el) if el.name == element.name)) {
                            declared.children.push(child.clone());
                        }
                    }
                }
                Some(declared)
            }
            (Some(declared), _) => Some(declared),
            (None, inherited) => inherited.cloned(),
        };
        if node.local_name() == "Representation" {
            let needs_base = segment
                .as_ref()
                .is_none_or(|segment| segment.local_name() == "SegmentBase");
            if needs_base {
                self.saw_segment_base = true;
            }
            let orig_segment = (allow_prefetch
                && segment
                    .as_ref()
                    .is_some_and(|s| s.local_name() == "SegmentTemplate"))
            .then(|| segment.clone())
            .flatten();
            if let Some(segment) = &mut segment {
                self.segment(segment, &base, node)?;
                if allow_prefetch {
                    match segment.local_name() {
                        "SegmentList" => self.register_segment_list(segment, current_group),
                        "SegmentTemplate" => {
                            if let Some(orig) = orig_segment.as_ref() {
                                self.register_segment_template(
                                    orig,
                                    segment,
                                    &base,
                                    node,
                                    period_duration,
                                    current_group,
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            if needs_base {
                if base == *parent && parent.path().ends_with(".mpd") {
                    return Err(PluginError::invalid("DASH 表示层缺少媒体地址"));
                }
                let local = self.url(&base, base.as_str(), "media", None)?;
                let mut element = Element {
                    name: "BaseURL".into(),
                    attributes: vec![],
                    children: vec![],
                };
                element.set_text(&local);
                node.children.insert(0, Node::Element(element));
            }
            if let Some(segment) = segment.take() {
                node.children.push(Node::Element(segment));
            }
            return Ok(());
        }
        let period_durations: Vec<Option<f64>> = if node.local_name() == "MPD" {
            let total = duration_seconds(node.attribute("mediaPresentationDuration"));
            let mut starts = Vec::new();
            for child in &node.children {
                if let Node::Element(el) = child {
                    if el.local_name() == "Period" {
                        starts.push((
                            duration_seconds(el.attribute("start")),
                            duration_seconds(el.attribute("duration")),
                        ));
                    }
                }
            }
            let mut computed = vec![None; starts.len()];
            let mut prev_end = 0.0;
            for (idx, &(start, declared)) in starts.iter().enumerate() {
                let start = start.unwrap_or(prev_end);
                let next_start = starts.get(idx + 1).and_then(|(s, _)| *s).or(total);
                let dur = declared.or_else(|| {
                    next_start
                        .map(|end| end - start)
                        .filter(|seconds| *seconds > 0.0)
                });
                if let Some(seconds) = dur {
                    prev_end = start + seconds;
                }
                computed[idx] = dur;
            }
            computed
        } else {
            Vec::new()
        };
        let is_mpd = node.local_name() == "MPD";
        let mut period_cursor = 0usize;
        for child in &mut node.children {
            if let Node::Element(element) = child {
                if element.local_name() == "Location" {
                    let local = self.url(&base, &element.text()?, "dash", None)?;
                    element.set_text(&local);
                } else {
                    let child_dur = if is_mpd && element.local_name() == "Period"
                    {
                        let d = period_durations.get(period_cursor).copied().flatten();
                        period_cursor += 1;
                        d
                    } else {
                        period_duration
                    };
                    self.node(
                        element,
                        &base,
                        segment.as_ref(),
                        child_dur,
                        current_group,
                        allow_prefetch,
                    )?;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn rewrite_mpd(
    bytes: &[u8],
    final_url: &Url,
    session: &Session,
    source: &Resource,
    prefix: &str,
) -> Result<Vec<u8>> {
    let mut root = parse(bytes)?;
    let is_dynamic = root.attribute("type") == Some("dynamic");
    if is_dynamic {
        session.set_accel_note(Some("直播或动态清单未启用预取".into()));
    }
    let mpd_duration = duration_seconds(root.attribute("mediaPresentationDuration"));
    let allow_prefetch = !is_dynamic && session.is_vod();
    let mut rewriter = Rewriter {
        session,
        source,
        prefix,
        adaptation_set_idx: 0,
        next_track_id: 100_000,
        indexed_entries: 0,
        registered_any: false,
        saw_segment_base: false,
    };
    rewriter.node(&mut root, final_url, None, mpd_duration, 0, allow_prefetch)?;
    if allow_prefetch && !rewriter.registered_any && !rewriter.saw_segment_base {
        session.set_accel_note(Some("当前清单缺少有限分段信息，未启用预取".into()));
    }
    let mut writer = Writer::new(Vec::new());
    write_xml(&root, &mut writer)?;
    Ok(writer.into_inner())
}

const OFFLINE_SEGMENTS: usize = 20_000;
const PREFETCH_MAX_ENTRIES: usize = 40_000;

fn duration_seconds(raw: Option<&str>) -> Option<f64> {
    static DURATION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^P(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+(?:\.\d+)?)S)?)?$").unwrap()
    });
    let matches = DURATION.captures(raw?)?;
    let seconds = [86_400.0, 3600.0, 60.0, 1.0]
        .into_iter()
        .enumerate()
        .map(|(index, unit)| matches.get(index + 1).map_or(0.0, |part| {
            part.as_str().parse::<f64>().unwrap_or(f64::INFINITY) * unit
        }))
        .sum::<f64>();
    seconds.is_finite().then_some(seconds)
}

fn offline_number(element: &Element, name: &str, fallback: u64) -> Result<u64> {
    element.attribute(name).map_or(Ok(fallback), |value| {
        value.parse().map_err(|_| PluginError::invalid("DASH 离线分段时间无效"))
    })
}

fn offline_address(raw: &str, representation: &Element, number: u64, time: u64) -> Result<String> {
    static TOKEN: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\$([^$]*)\$").unwrap());
    let mut replaced = String::new();
    let mut offset = 0;
    for token in TOKEN.captures_iter(raw) {
        let whole = token.get(0).unwrap();
        replaced.push_str(&raw[offset..whole.start()]);
        offset = whole.end();
        let word = token.get(1).unwrap().as_str();
        let (key, pattern) = word.split_once('%').map_or((word, None), |(key, pattern)| (key, Some(pattern)));
        let value = match key {
            "" => { replaced.push('$'); continue; }
            "RepresentationID" => {
                replaced.push_str(representation.attribute("id").unwrap_or_default());
                continue;
            }
            "Bandwidth" => offline_number(representation, "bandwidth", 0)?,
            "Number" => number,
            "Time" => time,
            _ => return Err(PluginError::new("UNSUPPORTED", "此 DASH 分段模板不能离线保存")),
        };
        let width = pattern.and_then(|value| value.strip_suffix('d'))
            .and_then(|value| value.parse::<usize>().ok()).unwrap_or(0);
        replaced.push_str(&format!("{value:0width$}"));
    }
    replaced.push_str(&raw[offset..]);
    Ok(replaced)
}

fn template_schedule<'a>(
    template: &'a Element,
    period_duration: Option<f64>,
    max_segments: usize,
) -> Result<(u64, u64, Vec<u64>, Option<&'a Element>)> {
    let number = offline_number(template, "startNumber", 1)?;
    let scale = offline_number(template, "timescale", 1)?;
    let origin = offline_number(template, "presentationTimeOffset", 0)?;
    if scale == 0 {
        return Err(PluginError::invalid("DASH timescale 无效"));
    }
    let end =
        period_duration.map(|seconds| origin.saturating_add((seconds * scale as f64).ceil() as u64));
    let mut times = Vec::new();
    let timeline = template.children.iter().find_map(|child| match child {
        Node::Element(node) if node.local_name() == "SegmentTimeline" => Some(node),
        _ => None,
    });
    if let Some(timeline) = timeline {
        let entries = timeline
            .children
            .iter()
            .filter_map(|child| match child {
                Node::Element(node) if node.local_name() == "S" => Some(node),
                _ => None,
            })
            .collect::<Vec<_>>();
        let mut time = 0;
        for (index, entry) in entries.iter().enumerate() {
            time = offline_number(entry, "t", time)?;
            let step = offline_number(entry, "d", 0)?;
            if step == 0 {
                return Err(PluginError::invalid("DASH 分段时长无效"));
            }
            let repeat = entry
                .attribute("r")
                .unwrap_or("0")
                .parse::<i64>()
                .map_err(|_| PluginError::invalid("DASH 分段重复次数无效"))?;
            let count = if repeat >= 0 {
                repeat as u64 + 1
            } else {
                let limit = entries
                    .get(index + 1)
                    .and_then(|node| node.attribute("t"))
                    .and_then(|value| value.parse::<u64>().ok())
                    .or(end)
                    .ok_or_else(|| PluginError::new("UNSUPPORTED", "DASH 分段没有确定终点"))?;
                limit.saturating_sub(time).div_ceil(step)
            };
            if count > max_segments.saturating_sub(times.len()) as u64 {
                return Err(PluginError::invalid("DASH 离线分段数量超限"));
            }
            for _ in 0..count {
                times.push(time);
                time = time
                    .checked_add(step)
                    .ok_or_else(|| PluginError::invalid("DASH 分段时间超限"))?;
            }
        }
    } else {
        let step = offline_number(template, "duration", 0)?;
        let end = end
            .filter(|end| *end > origin && step > 0)
            .ok_or_else(|| PluginError::new("UNSUPPORTED", "DASH 清单缺少有限分段时间"))?;
        let count = (end - origin).div_ceil(step);
        if count > max_segments as u64 {
            return Err(PluginError::invalid("DASH 离线分段数量超限"));
        }
        times.extend((0..count).map(|index| origin + index * step));
    }
    Ok((number, origin, times, timeline))
}

fn offline_template(
    template: &Element,
    representation: &Element,
    period_duration: Option<f64>,
    resource: &mut impl FnMut(&str) -> Result<String>,
) -> Result<Element> {
    let media = template.attribute("media").ok_or_else(|| PluginError::invalid("DASH 模板缺少媒体段"))?;
    let prefix = template.name.rsplit_once(':').map(|(prefix, _)| prefix);
    let element = |name: &str, attributes: Vec<(String, String)>| Element {
        name: prefix.map_or_else(|| name.to_owned(), |prefix| format!("{prefix}:{name}")),
        attributes,
        children: vec![],
    };
    let (number, origin, times, timeline) =
        template_schedule(template, period_duration, OFFLINE_SEGMENTS)?;
    let mut list = element("SegmentList", template.attributes.iter()
        .filter(|(key, _)| matches!(key.as_str(), "timescale" | "duration" | "startNumber" | "presentationTimeOffset"))
        .cloned().collect());
    if let Some(init) = template.attribute("initialization") {
        let address = offline_address(init, representation, number, times.first().copied().unwrap_or(origin))?;
        list.children.push(Node::Element(element("Initialization", vec![("sourceURL".into(), resource(&address)?)])));
    }
    if let Some(timeline) = timeline {
        list.children.push(Node::Element(timeline.clone()));
    }
    if times.is_empty() {
        return Err(PluginError::invalid("DASH 离线清单没有媒体段"));
    }
    for (index, time) in times.into_iter().enumerate() {
        let number = number.checked_add(index as u64).ok_or_else(|| PluginError::invalid("DASH 分段序号超限"))?;
        let address = offline_address(media, representation, number, time)?;
        let mut attributes = vec![("media".into(), resource(&address)?)];
        if let Some(index) = template.attribute("index") {
            let address = offline_address(index, representation, number, time)?;
            attributes.push(("index".into(), resource(&address)?));
        }
        list.children.push(Node::Element(element("SegmentURL", attributes)));
    }
    Ok(list)
}

pub(crate) fn offline_mpd(bytes: &[u8], mut resource: impl FnMut(&str) -> Result<String>) -> Result<Vec<u8>> {
    fn visit(
        node: &mut Element,
        duration: Option<f64>,
        resource: &mut impl FnMut(&str) -> Result<String>,
    ) -> Result<()> {
        let mut first = true;
        node.children.retain(|child| match child {
            Node::Element(element) if element.local_name() == "Location" => false,
            Node::Element(element) if element.local_name() == "Representation" => {
                std::mem::replace(&mut first, false)
            }
            _ => true,
        });
        let duration = if node.local_name() == "Period" {
            duration_seconds(node.attribute("duration")).or_else(|| {
                duration.map(|seconds| seconds - duration_seconds(node.attribute("start")).unwrap_or(0.0))
            })
        } else { duration };
        let representation = (node.local_name() == "Representation").then(|| Element {
            name: node.name.clone(), attributes: node.attributes.clone(), children: vec![],
        });
        for (name, value) in &mut node.attributes {
            if matches!(name.as_str(), "media" | "index" | "sourceURL") {
                *value = resource(value)?;
            }
        }
        for child in &mut node.children {
            let Node::Element(element) = child else { continue };
            match element.local_name() {
                "BaseURL" => element.set_text(&resource(&element.text()?)?),
                "SegmentTemplate" => {
                    let representation = representation.as_ref().ok_or_else(|| PluginError::invalid("DASH 清单缺少表示层"))?;
                    *element = offline_template(element, representation, duration, resource)?;
                }
                _ => visit(element, duration, resource)?,
            }
        }
        Ok(())
    }
    let mut root = parse(bytes)?;
    if root.attribute("type") == Some("dynamic") {
        return Err(PluginError::new("UNSUPPORTED", "直播 DASH 清单不能离线保存"));
    }
    let duration = duration_seconds(root.attribute("mediaPresentationDuration"));
    let periods = root.children.iter().enumerate().filter_map(|(slot, child)| match child {
        Node::Element(period) if period.local_name() == "Period" =>
            Some((slot, duration_seconds(period.attribute("start")), duration_seconds(period.attribute("duration")))),
        _ => None,
    }).collect::<Vec<_>>();
    let mut previous_end = 0.0;
    for (index, &(slot, start, declared)) in periods.iter().enumerate() {
        let start = start.unwrap_or(previous_end);
        let end = periods.get(index + 1).map_or(duration, |(_, start, _)| *start);
        if let Some(seconds) = declared.or_else(|| end.map(|end| end - start).filter(|seconds| *seconds > 0.0)) {
            previous_end = start + seconds;
            if declared.is_none() {
                let Node::Element(period) = &mut root.children[slot] else { unreachable!() };
                period.attributes.push(("duration".into(), format!("PT{seconds:.9}S")));
            }
        }
    }
    visit(&mut root, duration, &mut resource)?;
    let mut writer = Writer::new(Vec::new());
    write_xml(&root, &mut writer)?;
    Ok(writer.into_inner())
}

pub(crate) fn extract_single_track_segments(bytes: &[u8]) -> Result<Vec<usize>> {
    let root = parse(bytes)?;
    let mut adaptation_sets = Vec::new();
    for child in &root.children {
        if let Node::Element(period) = child {
            if period.local_name() == "Period" {
                for node in &period.children {
                    if let Node::Element(set) = node {
                        if set.local_name() == "AdaptationSet" {
                            adaptation_sets.push(set);
                        }
                    }
                }
            }
        }
    }
    if adaptation_sets.len() != 1 {
        return Err(PluginError::new(
            "UNSUPPORTED",
            "多轨道 DASH 离线包暂不支持合并导出",
        ));
    }
    let mut slots = Vec::new();
    for rep_node in &adaptation_sets[0].children {
        let Node::Element(rep) = rep_node else { continue };
        if rep.local_name() != "Representation" {
            continue;
        }
        for list_node in &rep.children {
            let Node::Element(list) = list_node else { continue };
            if list.local_name() != "SegmentList" {
                continue;
            }
            for item_node in &list.children {
                let Node::Element(item) = item_node else { continue };
                let raw = match item.local_name() {
                    "Initialization" => item.attribute("sourceURL"),
                    "SegmentURL" => item.attribute("media"),
                    _ => None,
                };
                if let Some(raw) = raw {
                    let trimmed = raw.strip_prefix("./").unwrap_or(raw);
                    let slot = trimmed
                        .parse::<usize>()
                        .map_err(|_| PluginError::invalid("DASH 离线分段引用无效"))?;
                    slots.push(slot);
                }
            }
        }
    }
    if slots.is_empty() {
        return Err(PluginError::invalid("DASH 离线清单缺少可导出分段"));
    }
    Ok(slots)
}
