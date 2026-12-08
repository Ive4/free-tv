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
}
impl Rewriter<'_> {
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

    fn node(&self, node: &mut Element, parent: &Url, inherited: Option<&Element>) -> Result<()> {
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
            if let Some(segment) = &mut segment {
                self.segment(segment, &base, node)?;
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
        for child in &mut node.children {
            if let Node::Element(element) = child {
                if element.local_name() == "Location" {
                    let local = self.url(&base, &element.text()?, "dash", None)?;
                    element.set_text(&local);
                } else {
                    self.node(element, &base, segment.as_ref())?;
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
    Rewriter {
        session,
        source,
        prefix,
    }
    .node(&mut root, final_url, None)?;
    let mut writer = Writer::new(Vec::new());
    write_xml(&root, &mut writer)?;
    Ok(writer.into_inner())
}
