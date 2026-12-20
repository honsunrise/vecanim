//! Standards-compliant CSS parsing and selector matching for SVG stylesheets
//! and inline `style` attributes, backed by `cssparser` and `selectors`.

use std::borrow::{Borrow, Cow};
use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroUsize;
use std::ptr::NonNull;

use cssparser::{
    AtRuleParser, BasicParseError, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, SourcePosition, StyleSheetParser,
    ToCss, Token, parse_important,
};
use precomputed_hash::PrecomputedHash;
use roxmltree::{Node, NodeId};
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::bloom::BloomFilter;
use selectors::context::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, QuirksMode,
    SelectorCaches,
};
use selectors::matching::{ElementSelectorFlags, matches_selector};
use selectors::parser::{
    Combinator, Component, NonTSPseudoClass, ParseRelative, Parser as SelectorParserTrait,
    PseudoElement, SelectorImpl, SelectorList, SelectorParseErrorKind,
};
use selectors::visitor::{SelectorListKind, SelectorVisitor};
use selectors::{Element, OpaqueElement};

/// FNV-1a 32-bit hash for `PrecomputedHash`.
#[inline]
fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Owned CSS atom with a precomputed hash for `selectors::SelectorImpl`.
#[derive(Clone, Debug, Default, Eq)]
struct CssAtom {
    text: String,
    hash: u32,
}

impl CssAtom {
    #[inline]
    fn as_str(&self) -> &str {
        self.text.as_str()
    }
}

impl PartialEq for CssAtom {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash && self.text == other.text
    }
}

impl std::hash::Hash for CssAtom {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.text.hash(state);
    }
}

impl<'a> From<&'a str> for CssAtom {
    #[inline]
    fn from(value: &'a str) -> Self {
        Self {
            text: value.to_owned(),
            hash: fnv1a_32(value.as_bytes()),
        }
    }
}

impl Borrow<str> for CssAtom {
    #[inline]
    fn borrow(&self) -> &str {
        self.text.as_str()
    }
}

impl AsRef<str> for CssAtom {
    #[inline]
    fn as_ref(&self) -> &str {
        self.text.as_str()
    }
}

impl PrecomputedHash for CssAtom {
    #[inline]
    fn precomputed_hash(&self) -> u32 {
        self.hash
    }
}

impl ToCss for CssAtom {
    fn to_css<W>(&self, dest: &mut W) -> fmt::Result
    where
        W: fmt::Write,
    {
        dest.write_str(&self.text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SvgPseudoClass {
    Hover,
    Link,
    NeverMatches(String),
}

impl NonTSPseudoClass for SvgPseudoClass {
    fn is_active_or_hover(&self) -> bool {
        matches!(self, Self::Hover)
    }

    fn is_user_action_state(&self) -> bool {
        !matches!(self, Self::Link)
    }
}

impl ToCss for SvgPseudoClass {
    fn to_css<W>(&self, dest: &mut W) -> fmt::Result
    where
        W: fmt::Write,
    {
        match self {
            Self::Hover => dest.write_str(":hover"),
            Self::Link => dest.write_str(":link"),
            Self::NeverMatches(name) => {
                dest.write_str(":")?;
                dest.write_str(name)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SvgPseudoElement {}

impl PseudoElement for SvgPseudoElement {}

impl ToCss for SvgPseudoElement {
    fn to_css<W>(&self, _dest: &mut W) -> fmt::Result
    where
        W: fmt::Write,
    {
        match *self {}
    }
}

#[derive(Clone, Debug)]
struct SvgSelectorImpl;

impl SelectorImpl for SvgSelectorImpl {
    type ExtraMatchingData<'a> = ();
    type AttrValue = CssAtom;
    type Identifier = CssAtom;
    type LocalName = CssAtom;
    type NamespaceUrl = CssAtom;
    type NamespacePrefix = CssAtom;
    type BorrowedNamespaceUrl = str;
    type BorrowedLocalName = str;
    type NonTSPseudoClass = SvgPseudoClass;
    type PseudoElement = SvgPseudoElement;
}

/// Per-stylesheet `@namespace` declarations mapping optional prefixes to namespace URIs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CssNamespaces {
    pub default_ns: Option<String>,
    pub prefixes: HashMap<String, String>,
}

impl CssNamespaces {
    pub(crate) fn is_empty(&self) -> bool {
        self.default_ns.is_none() && self.prefixes.is_empty()
    }
}

struct SvgSelectorParser<'a> {
    namespaces: Option<&'a CssNamespaces>,
}

impl<'i> SelectorParserTrait<'i> for SvgSelectorParser<'_> {
    type Impl = SvgSelectorImpl;
    type Error = SelectorParseErrorKind;

    fn parse_is_and_where(&self) -> bool {
        true
    }

    fn parse_nth_child_of(&self) -> bool {
        true
    }

    fn parse_non_ts_pseudo_class(
        &self,
        name: &str,
    ) -> Result<SvgPseudoClass, ParseError<Self::Error>> {
        if name.eq_ignore_ascii_case("hover") {
            return Ok(SvgPseudoClass::Hover);
        }
        if name.eq_ignore_ascii_case("link") || name.eq_ignore_ascii_case("any-link") {
            return Ok(SvgPseudoClass::Link);
        }
        if name.eq_ignore_ascii_case("focus")
            || name.eq_ignore_ascii_case("active")
            || name.eq_ignore_ascii_case("focus-within")
            || name.eq_ignore_ascii_case("focus-visible")
            || name.eq_ignore_ascii_case("visited")
            || name.eq_ignore_ascii_case("target")
            || name.eq_ignore_ascii_case("enabled")
            || name.eq_ignore_ascii_case("disabled")
            || name.eq_ignore_ascii_case("checked")
        {
            return Ok(SvgPseudoClass::NeverMatches(name.to_ascii_lowercase()));
        }
        Err(ParseError::custom(
            SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
        ))
    }

    fn default_namespace(&self) -> Option<CssAtom> {
        self.namespaces
            .and_then(|ns| ns.default_ns.as_deref())
            .map(CssAtom::from)
    }

    fn namespace_for_prefix(&self, prefix: &CssAtom) -> Option<CssAtom> {
        self.namespaces
            .and_then(|ns| ns.prefixes.get(prefix.as_str()))
            .map(|uri| CssAtom::from(uri.as_str()))
    }
}

#[derive(Clone, Copy, Debug)]
struct SvgElement<'a> {
    node: Node<'a, 'a>,
    allow_hover: bool,
    style_overrides: Option<&'a HashMap<NodeId, String>>,
    hide_path_length_node: Option<NodeId>,
    shadow_root: Option<NodeId>,
}

impl<'a> SvgElement<'a> {
    #[inline]
    fn with_node(self, node: Node<'a, 'a>) -> Self {
        Self { node, ..self }
    }
}

impl<'a> Element for SvgElement<'a> {
    type Impl = SvgSelectorImpl;

    #[inline]
    fn opaque(&self) -> OpaqueElement {
        let id = self.node.id().get() as usize + 1;
        OpaqueElement::from_ptr(NonNull::without_provenance(
            NonZeroUsize::new(id).expect("non-zero node id"),
        ))
    }

    #[inline]
    fn parent_element(&self) -> Option<Self> {
        if self.shadow_root == Some(self.node.id()) {
            return None;
        }
        self.node.parent_element().map(|n| self.with_node(n))
    }

    #[inline]
    fn parent_node_is_shadow_root(&self) -> bool {
        self.shadow_root == Some(self.node.id())
    }

    #[inline]
    fn containing_shadow_host(&self) -> Option<Self> {
        None
    }

    #[inline]
    fn is_pseudo_element(&self) -> bool {
        false
    }

    #[inline]
    fn prev_sibling_element(&self) -> Option<Self> {
        if self.shadow_root == Some(self.node.id()) {
            return None;
        }
        self.node.prev_sibling_element().map(|n| self.with_node(n))
    }

    #[inline]
    fn next_sibling_element(&self) -> Option<Self> {
        if self.shadow_root == Some(self.node.id()) {
            return None;
        }
        self.node.next_sibling_element().map(|n| self.with_node(n))
    }

    #[inline]
    fn first_element_child(&self) -> Option<Self> {
        self.node
            .children()
            .find(|n| n.is_element())
            .map(|n| self.with_node(n))
    }

    #[inline]
    fn is_html_element_in_html_document(&self) -> bool {
        false
    }

    #[inline]
    fn has_local_name(&self, local_name: &str) -> bool {
        self.node.tag_name().name() == local_name
    }

    #[inline]
    fn has_namespace(&self, ns: &str) -> bool {
        if ns.is_empty() {
            self.node.tag_name().namespace().is_none()
        } else {
            self.node.tag_name().namespace() == Some(ns)
        }
    }

    #[inline]
    fn is_same_type(&self, other: &Self) -> bool {
        self.node.tag_name().name() == other.node.tag_name().name()
            && self.node.tag_name().namespace() == other.node.tag_name().namespace()
    }

    fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&CssAtom>,
        local_name: &CssAtom,
        operation: &AttrSelectorOperation<&CssAtom>,
    ) -> bool {
        let local = local_name.as_str();
        if self.hide_path_length_node == Some(self.node.id())
            && local == "pathLength"
            && matches!(ns, NamespaceConstraint::Specific(u) if u.as_str().is_empty())
        {
            return false;
        }
        let mut skip_no_ns_style = false;
        if let Some(overrides) = self.style_overrides
            && local == "style"
            && (matches!(ns, NamespaceConstraint::Any)
                || matches!(ns, NamespaceConstraint::Specific(u) if u.as_str().is_empty()))
            && let Some(style_val) = overrides.get(&self.node.id())
        {
            let matched = !style_val.is_empty() && operation.eval_str(style_val.as_str());
            if matched || !matches!(ns, NamespaceConstraint::Any) {
                return matched;
            }
            skip_no_ns_style = true;
        }

        match ns {
            NamespaceConstraint::Specific(u) if u.as_str().is_empty() => self
                .node
                .attribute(local)
                .is_some_and(|val| operation.eval_str(val)),
            NamespaceConstraint::Any => self.node.attributes().any(|a| {
                if skip_no_ns_style && a.namespace().is_none() && a.name() == "style" {
                    return false;
                }
                if self.hide_path_length_node == Some(self.node.id())
                    && a.namespace().is_none()
                    && a.name() == "pathLength"
                {
                    return false;
                }
                a.name() == local && operation.eval_str(a.value())
            }),
            NamespaceConstraint::Specific(uri) => {
                let target_uri = uri.as_str();
                self.node.attributes().any(|a| {
                    a.name() == local
                        && a.namespace() == Some(target_uri)
                        && operation.eval_str(a.value())
                })
            }
        }
    }

    #[inline]
    fn match_non_ts_pseudo_class(
        &self,
        pc: &SvgPseudoClass,
        _context: &mut MatchingContext<Self::Impl>,
    ) -> bool {
        match pc {
            SvgPseudoClass::Hover => self.allow_hover,
            SvgPseudoClass::Link => self.is_link(),
            SvgPseudoClass::NeverMatches(_) => false,
        }
    }

    #[inline]
    fn match_pseudo_element(
        &self,
        pe: &SvgPseudoElement,
        _context: &mut MatchingContext<Self::Impl>,
    ) -> bool {
        match *pe {}
    }

    #[inline]
    fn apply_selector_flags(&self, _flags: ElementSelectorFlags) {}

    #[inline]
    fn is_link(&self) -> bool {
        self.node.tag_name().name() == "a"
            && matches!(
                self.node.tag_name().namespace(),
                None | Some("http://www.w3.org/2000/svg")
            )
            && (self.node.attribute("href").is_some()
                || self
                    .node
                    .attribute(("http://www.w3.org/1999/xlink", "href"))
                    .is_some())
    }

    #[inline]
    fn is_html_slot_element(&self) -> bool {
        false
    }

    #[inline]
    fn has_id(&self, id: &CssAtom, case_sensitivity: CaseSensitivity) -> bool {
        self.node
            .attribute("id")
            .is_some_and(|v| case_sensitivity.eq(v.as_bytes(), id.as_str().as_bytes()))
    }

    #[inline]
    fn has_class(&self, name: &CssAtom, case_sensitivity: CaseSensitivity) -> bool {
        self.node.attribute("class").is_some_and(|c| {
            c.split(selectors::attr::SELECTOR_WHITESPACE)
                .any(|tok| case_sensitivity.eq(tok.as_bytes(), name.as_str().as_bytes()))
        })
    }

    #[inline]
    fn has_custom_state(&self, _name: &CssAtom) -> bool {
        false
    }

    #[inline]
    fn imported_part(&self, _name: &CssAtom) -> Option<CssAtom> {
        None
    }

    #[inline]
    fn is_part(&self, _name: &CssAtom) -> bool {
        false
    }

    #[inline]
    fn is_empty(&self) -> bool {
        !self.node.children().any(|c| {
            c.is_element() || (c.is_text() && c.text().is_some_and(|t| !t.is_empty()))
        })
    }

    #[inline]
    fn is_root(&self) -> bool {
        self.shadow_root.is_none() && self.node.parent_element().is_none()
    }

    #[inline]
    fn add_element_unique_hashes(&self, _filter: &mut BloomFilter) -> bool {
        false
    }
}

#[inline]
fn unpack_specificity(packed: u32) -> (u16, u16, u16) {
    let mask = (1u32 << 10) - 1;
    (
        (packed >> 20) as u16,
        ((packed >> 10) & mask) as u16,
        (packed & mask) as u16,
    )
}

fn parse_selector_list_with_ns(
    sel: &str,
    namespaces: Option<&CssNamespaces>,
) -> Option<SelectorList<SvgSelectorImpl>> {
    let mut parser = Parser::new(sel);
    let sel_parser = SvgSelectorParser { namespaces };
    SelectorList::parse(&sel_parser, &mut parser, ParseRelative::No).ok()
}

fn selector_specificity_with_opts<'a>(
    sel: &str,
    node: Node<'a, 'a>,
    allow_hover: bool,
    style_overrides: Option<&'a HashMap<NodeId, String>>,
    hide_path_length_node: Option<NodeId>,
    shadow_root: Option<NodeId>,
    namespaces: Option<&CssNamespaces>,
) -> Option<(u16, u16, u16)> {
    let list = parse_selector_list_with_ns(sel, namespaces)?;
    let el = SvgElement {
        node,
        allow_hover,
        style_overrides,
        hide_path_length_node,
        shadow_root,
    };
    let mut caches = SelectorCaches::default();
    let mut ctx = MatchingContext::new(
        MatchingMode::Normal,
        None,
        &mut caches,
        QuirksMode::NoQuirks,
        NeedsSelectorFlags::No,
        MatchingForInvalidation::No,
    );
    let mut best: Option<u32> = None;
    for selector in list.slice() {
        if matches_selector(selector, 0, None, el, &mut ctx) {
            let spec = selector.specificity();
            best = Some(best.map_or(spec, |cur| cur.max(spec)));
        }
    }
    best.map(unpack_specificity)
}

pub(crate) fn selector_specificity_if_matches_ns(
    sel: &str,
    node: Node<'_, '_>,
    namespaces: Option<&CssNamespaces>,
) -> Option<(u16, u16, u16)> {
    selector_specificity_with_opts(sel, node, false, None, None, None, namespaces)
}

pub(crate) fn selector_specificity_if_matches_in_shadow_ns(
    sel: &str,
    node: Node<'_, '_>,
    shadow_root: Option<NodeId>,
    namespaces: Option<&CssNamespaces>,
) -> Option<(u16, u16, u16)> {
    selector_specificity_with_opts(sel, node, false, None, None, shadow_root, namespaces)
}

pub(crate) fn selector_specificity_if_matches_without_path_length_ns(
    sel: &str,
    node: Node<'_, '_>,
    namespaces: Option<&CssNamespaces>,
) -> Option<(u16, u16, u16)> {
    selector_specificity_with_opts(sel, node, false, None, Some(node.id()), None, namespaces)
}

pub(crate) fn selector_specificity_if_matches_hover_ns(
    sel: &str,
    node: Node<'_, '_>,
    namespaces: Option<&CssNamespaces>,
) -> Option<(u16, u16, u16)> {
    selector_specificity_with_opts(sel, node, true, None, None, None, namespaces)
}

pub(crate) fn selector_specificity_if_matches_with_styles_ns<'a>(
    sel: &str,
    node: Node<'a, 'a>,
    style_overrides: &'a HashMap<NodeId, String>,
    namespaces: Option<&CssNamespaces>,
) -> Option<(u16, u16, u16)> {
    selector_specificity_with_opts(sel, node, false, Some(style_overrides), None, None, namespaces)
}

pub(crate) fn selector_has_unsupported_syntax_ns(
    sel: &str,
    namespaces: Option<&CssNamespaces>,
) -> bool {
    parse_selector_list_with_ns(sel, namespaces).is_none()
}

pub(crate) fn selector_is_positional_ns(
    sel: &str,
    namespaces: Option<&CssNamespaces>,
) -> bool {
    struct PositionalVisitor {
        found: bool,
    }
    impl SelectorVisitor for PositionalVisitor {
        type Impl = SvgSelectorImpl;

        fn visit_complex_selector(&mut self, combinator_to_right: Option<Combinator>) -> bool {
            if matches!(
                combinator_to_right,
                Some(Combinator::NextSibling | Combinator::LaterSibling)
            ) {
                self.found = true;
                return false;
            }
            true
        }

        fn visit_simple_selector(&mut self, comp: &Component<SvgSelectorImpl>) -> bool {
            if matches!(
                comp,
                Component::Nth(_) | Component::NthOf(_) | Component::Empty
            ) {
                self.found = true;
                return false;
            }
            true
        }
    }
    let Some(list) = parse_selector_list_with_ns(sel, namespaces) else {
        return false;
    };
    let mut visitor = PositionalVisitor { found: false };
    for s in list.slice() {
        s.visit(&mut visitor);
        if visitor.found {
            return true;
        }
    }
    false
}

/// Scans a `cssparser` token stream for `[...]` attribute selectors matching `attr_name`
/// (case-sensitively per SVG/XML, including namespace-qualified forms `[|attr]`, `[*|attr]`,
/// `[ns|attr]` and CSS escape sequences). Always drains nested blocks so `cssparser::parse_entirely`
/// never fails when an attribute selector carries an operator/value (`[pathLength="1"]`).
fn scan_tokens_for_attr_selector(input: &mut Parser<'_>, attr_name: &str) -> bool {
    while let Ok(tok) = input.next() {
        match tok {
            Token::SquareBracketBlock => {
                let matched = input
                    .parse_nested_block(|nested| -> Result<bool, ParseError<()>> {
                        let mut hit = false;
                        if let Ok(first) = nested.next() {
                            match first {
                                Token::Delim('|') => {
                                    if let Ok(Token::Ident(name)) = nested.next() {
                                        hit = name.as_ref() == attr_name;
                                    }
                                }
                                Token::Delim('*') => {
                                    if nested.expect_delim('|').is_ok()
                                        && let Ok(Token::Ident(name)) = nested.next()
                                    {
                                        hit = name.as_ref() == attr_name;
                                    }
                                }
                                Token::Ident(first_ident) => {
                                    let first_owned = first_ident.to_string();
                                    let state = nested.state();
                                    if matches!(nested.next_including_whitespace(), Ok(Token::Delim('|')))
                                        && matches!(
                                            nested.next_including_whitespace(),
                                            Ok(Token::Ident(_))
                                        )
                                    {
                                        // Explicitly namespace-qualified attribute (`[x|attr]`)
                                        // never matches unprefixed SVG attributes.
                                        hit = false;
                                    } else {
                                        nested.reset(&state);
                                        hit = first_owned == attr_name;
                                    }
                                }
                                _ => {}
                            }
                        }
                        while nested.next().is_ok() {}
                        Ok(hit)
                    })
                    .unwrap_or(false);
                if matched {
                    return true;
                }
            }
            Token::ParenthesisBlock | Token::Function(_) | Token::CurlyBracketBlock => {
                let matched = input
                    .parse_nested_block(|nested| -> Result<bool, ParseError<()>> {
                        let hit = scan_tokens_for_attr_selector(nested, attr_name);
                        while nested.next().is_ok() {}
                        Ok(hit)
                    })
                    .unwrap_or(false);
                if matched {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Checks whether a standalone CSS selector contains an attribute selector
/// `[<attr_name>...]` (case-sensitively per SVG/XML, including namespace-qualified forms
/// and CSS escapes such as `[stop\-color]`), honoring optional stylesheet `@namespace` rules.
pub(crate) fn selector_mentions_attr_ns(
    sel: &str,
    attr_name: &str,
    namespaces: Option<&CssNamespaces>,
) -> bool {
    if !sel.contains('[') {
        return false;
    }
    if let Some(list) = parse_selector_list_with_ns(sel, namespaces) {
        struct AttrVisitor<'a> {
            target: &'a str,
            found: bool,
        }
        impl SelectorVisitor for AttrVisitor<'_> {
            type Impl = SvgSelectorImpl;

            fn visit_attribute_selector(
                &mut self,
                namespace: &NamespaceConstraint<&CssAtom>,
                local_name: &CssAtom,
                _local_name_lower: &CssAtom,
            ) -> bool {
                let matches_unprefixed_ns = match namespace {
                    NamespaceConstraint::Any => true,
                    NamespaceConstraint::Specific(u) => u.as_str().is_empty(),
                };
                if matches_unprefixed_ns && local_name.as_str() == self.target {
                    self.found = true;
                    return false;
                }
                true
            }
        }
        let mut visitor = AttrVisitor {
            target: attr_name,
            found: false,
        };
        for s in list.slice() {
            s.visit(&mut visitor);
            if visitor.found {
                return true;
            }
        }
        return false;
    }
    let mut parser = Parser::new(sel);
    scan_tokens_for_attr_selector(&mut parser, attr_name)
}

/// Returns `true` when `sel` references unprefixed `[<attr_name>...]` in a negated
/// (`:not(...)`) or non-subject (ancestor/sibling) context where stripping `attr_name`
/// from one element could activate new rules or alter matching on other elements.
pub(crate) fn selector_has_unsafe_attr_context_ns(
    sel: &str,
    attr_name: &str,
    namespaces: Option<&CssNamespaces>,
) -> bool {
    if !selector_mentions_attr_ns(sel, attr_name, namespaces) {
        return false;
    }
    let Some(list) = parse_selector_list_with_ns(sel, namespaces) else {
        return true;
    };

    struct AnyAttrVisitor<'a> {
        target: &'a str,
        found: bool,
    }
    impl SelectorVisitor for AnyAttrVisitor<'_> {
        type Impl = SvgSelectorImpl;

        fn visit_attribute_selector(
            &mut self,
            namespace: &NamespaceConstraint<&CssAtom>,
            local_name: &CssAtom,
            _local_name_lower: &CssAtom,
        ) -> bool {
            let matches_unprefixed = match namespace {
                NamespaceConstraint::Any => true,
                NamespaceConstraint::Specific(u) => u.as_str().is_empty(),
            };
            if matches_unprefixed && local_name.as_str() == self.target {
                self.found = true;
                return false;
            }
            true
        }
    }

    fn selector_slice_mentions_attr(
        slice: &[selectors::parser::Selector<SvgSelectorImpl>],
        target: &str,
    ) -> bool {
        let mut v = AnyAttrVisitor {
            target,
            found: false,
        };
        for s in slice {
            s.visit(&mut v);
            if v.found {
                return true;
            }
        }
        false
    }

    struct UnsafeAttrContextVisitor<'a> {
        target: &'a str,
        in_non_subject: bool,
        unsafe_ctx: bool,
    }

    impl SelectorVisitor for UnsafeAttrContextVisitor<'_> {
        type Impl = SvgSelectorImpl;

        fn visit_complex_selector(&mut self, combinator_to_right: Option<Combinator>) -> bool {
            if combinator_to_right.is_some() {
                self.in_non_subject = true;
            }
            true
        }

        fn visit_selector_list(
            &mut self,
            list_kind: SelectorListKind,
            list: &[selectors::parser::Selector<SvgSelectorImpl>],
        ) -> bool {
            if self.in_non_subject
                || list_kind.intersects(
                    SelectorListKind::NEGATION | SelectorListKind::NTH_OF | SelectorListKind::HAS,
                )
            {
                if selector_slice_mentions_attr(list, self.target) {
                    self.unsafe_ctx = true;
                    return false;
                }
                return true;
            }
            for s in list {
                let mut inner = UnsafeAttrContextVisitor {
                    target: self.target,
                    in_non_subject: false,
                    unsafe_ctx: false,
                };
                s.visit(&mut inner);
                if inner.unsafe_ctx {
                    self.unsafe_ctx = true;
                    return false;
                }
            }
            true
        }

        fn visit_attribute_selector(
            &mut self,
            namespace: &NamespaceConstraint<&CssAtom>,
            local_name: &CssAtom,
            _local_name_lower: &CssAtom,
        ) -> bool {
            if self.in_non_subject {
                let matches_unprefixed = match namespace {
                    NamespaceConstraint::Any => true,
                    NamespaceConstraint::Specific(u) => u.as_str().is_empty(),
                };
                if matches_unprefixed && local_name.as_str() == self.target {
                    self.unsafe_ctx = true;
                    return false;
                }
            }
            true
        }
    }

    for s in list.slice() {
        let mut visitor = UnsafeAttrContextVisitor {
            target: attr_name,
            in_non_subject: false,
            unsafe_ctx: false,
        };
        s.visit(&mut visitor);
        if visitor.unsafe_ctx {
            return true;
        }
    }
    false
}

const MAX_CSS_NESTING_DEPTH: usize = 64;

fn stylesheet_mentions_attr_recursive(
    css: &str,
    attr_name: &str,
    allow_namespace: bool,
    namespaces: &mut CssNamespaces,
    depth: usize,
) -> bool {
    if depth >= MAX_CSS_NESTING_DEPTH || !css.contains('[') {
        return false;
    }
    let mut seen_non_ns = !allow_namespace;
    for item in parse_stylesheet_items(css) {
        match item {
            CssSheetItem::AtRule {
                name,
                prelude,
                block: None,
            } => {
                if !seen_non_ns {
                    if let Some((prefix, uri)) = parse_namespace_rule(&name, prelude) {
                        match prefix {
                            Some(p) => {
                                namespaces.prefixes.insert(p, uri);
                            }
                            None => {
                                namespaces.default_ns = Some(uri);
                            }
                        }
                    } else if !name.eq_ignore_ascii_case("charset")
                        && !name.eq_ignore_ascii_case("import")
                    {
                        seen_non_ns = true;
                    }
                }
            }
            CssSheetItem::QualifiedRule { prelude, .. } => {
                seen_non_ns = true;
                let ns_opt = (!namespaces.is_empty()).then_some(&*namespaces);
                if selector_mentions_attr_ns(prelude, attr_name, ns_opt) {
                    return true;
                }
            }
            CssSheetItem::AtRule {
                name,
                block: Some(block),
                ..
            } if is_grouping_at_rule(&name) => {
                seen_non_ns = true;
                if stylesheet_mentions_attr_recursive(block, attr_name, false, namespaces, depth + 1)
                {
                    return true;
                }
            }
            CssSheetItem::AtRule { .. } => {
                seen_non_ns = true;
            }
        }
    }
    false
}

/// Checks whether a CSS stylesheet (including nested grouping at-rules like `@media` and
/// `@namespace` declarations) contains any selector mentioning `[<attr_name>...]`,
/// ignoring declaration bodies.
pub(crate) fn stylesheet_mentions_attr(css: &str, attr_name: &str) -> bool {
    let mut namespaces = CssNamespaces::default();
    stylesheet_mentions_attr_recursive(css, attr_name, true, &mut namespaces, 0)
}

#[inline]
pub(crate) fn is_grouping_at_rule(name: &str) -> bool {
    name.eq_ignore_ascii_case("media")
        || name.eq_ignore_ascii_case("supports")
        || name.eq_ignore_ascii_case("layer")
        || name.eq_ignore_ascii_case("container")
        || name.eq_ignore_ascii_case("scope")
        || name.eq_ignore_ascii_case("document")
}

/// Returns `true` when an `@media` prelude unconditionally applies (empty or contains
/// a bare `all` / `only all` media query branch).
pub(crate) fn is_unconditional_media_prelude(prelude: &str) -> bool {
    let trimmed = trim_css_ws(prelude);
    if trimmed.is_empty() {
        return true;
    }
    for branch in split_css_selector_list(trimmed) {
        let mut parser = Parser::new(branch);
        let mut idents: Vec<String> = Vec::new();
        let mut simple = true;
        while let Ok(tok) = parser.next() {
            match tok {
                Token::Ident(s) => idents.push(s.as_ref().to_ascii_lowercase()),
                _ => {
                    simple = false;
                    break;
                }
            }
        }
        if simple
            && (idents.is_empty()
                || (idents.len() == 1 && idents[0] == "all")
                || (idents.len() == 2 && idents[0] == "only" && idents[1] == "all"))
        {
            return true;
        }
    }
    false
}

#[derive(Clone, Copy)]
struct CalcVal {
    value: f32,
    is_length: bool,
}

/// Evaluates a CSS `calc(...)` expression (including nested `calc(...)`, `+`, `-`, `*`, `/`,
/// parentheses, absolute length units `px`/`pt`/`pc`/`in`/`cm`/`mm`/`q`, unitless numbers, and
/// `%` when `percent_base` is provided) into `(px_value, used_percent)`.
pub(crate) fn eval_css_calc_px(raw: &str, percent_base: Option<f32>) -> Option<(f32, bool)> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 6 || !bytes[..5].eq_ignore_ascii_case(b"calc(") || bytes[bytes.len() - 1] != b')'
    {
        return None;
    }
    let mut parser = Parser::new(&trimmed[5..trimmed.len() - 1]);
    let mut used_pct = false;
    let val = parse_calc_sum(&mut parser, percent_base, &mut used_pct, 0)?;
    parser.skip_whitespace();
    if !parser.is_exhausted() || !val.value.is_finite() {
        return None;
    }
    Some((val.value, used_pct))
}

/// Evaluates a unitless/percentage CSS `calc(...)` expression (e.g. for `opacity`), rejecting length units.
pub(crate) fn eval_css_calc_number(raw: &str, percent_base: Option<f32>) -> Option<f32> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 6 || !bytes[..5].eq_ignore_ascii_case(b"calc(") || bytes[bytes.len() - 1] != b')'
    {
        return None;
    }
    let mut parser = Parser::new(&trimmed[5..trimmed.len() - 1]);
    let mut used_pct = false;
    let val = parse_calc_sum(&mut parser, percent_base, &mut used_pct, 0)?;
    parser.skip_whitespace();
    if !parser.is_exhausted() || !val.value.is_finite() || (val.is_length && !used_pct) {
        return None;
    }
    Some(val.value)
}

/// Evaluates a CSS `calc(...)` angle expression (`deg`/`rad`/`grad`/`turn` combined with `+`, `-`, `*`, `/`)
/// into degrees.
pub(crate) fn eval_css_calc_angle_deg(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 6 || !bytes[..5].eq_ignore_ascii_case(b"calc(") || bytes[bytes.len() - 1] != b')'
    {
        return None;
    }
    let mut parser = Parser::new(&trimmed[5..trimmed.len() - 1]);
    let val = parse_calc_angle_sum(&mut parser, 0)?;
    parser.skip_whitespace();
    if !parser.is_exhausted() || !val.value.is_finite() || !val.is_length {
        return None;
    }
    Some(val.value)
}

fn parse_calc_angle_sum(parser: &mut Parser<'_>, depth: u8) -> Option<CalcVal> {
    if depth > 16 {
        return None;
    }
    let mut acc = parse_calc_angle_product(parser, depth)?;
    loop {
        let state = parser.state();
        let mut saw_ws_before = false;
        loop {
            let ws_state = parser.state();
            if matches!(parser.next_including_whitespace(), Ok(Token::WhiteSpace(_))) {
                saw_ws_before = true;
            } else {
                parser.reset(&ws_state);
                break;
            }
        }
        let op = match parser.next_including_whitespace() {
            Ok(Token::Delim('+')) => '+',
            Ok(Token::Delim('-')) => '-',
            _ => {
                parser.reset(&state);
                break;
            }
        };
        if !saw_ws_before || !matches!(parser.next_including_whitespace(), Ok(Token::WhiteSpace(_)))
        {
            return None;
        }
        let rhs = parse_calc_angle_product(parser, depth)?;
        if acc.is_length != rhs.is_length {
            return None;
        }
        acc.value = if op == '+' {
            acc.value + rhs.value
        } else {
            acc.value - rhs.value
        };
    }
    acc.value.is_finite().then_some(acc)
}

fn parse_calc_angle_product(parser: &mut Parser<'_>, depth: u8) -> Option<CalcVal> {
    let mut acc = parse_calc_angle_atom(parser, depth)?;
    loop {
        let state = parser.state();
        match parser.next() {
            Ok(Token::Delim('*')) => {
                let rhs = parse_calc_angle_atom(parser, depth)?;
                if acc.is_length && rhs.is_length {
                    return None;
                }
                acc = CalcVal {
                    value: acc.value * rhs.value,
                    is_length: acc.is_length || rhs.is_length,
                };
            }
            Ok(Token::Delim('/')) => {
                let rhs = parse_calc_angle_atom(parser, depth)?;
                if rhs.value == 0.0 || (!acc.is_length && rhs.is_length) {
                    return None;
                }
                acc = CalcVal {
                    value: acc.value / rhs.value,
                    is_length: acc.is_length && !rhs.is_length,
                };
            }
            _ => {
                parser.reset(&state);
                break;
            }
        }
    }
    acc.value.is_finite().then_some(acc)
}

fn parse_calc_angle_atom(parser: &mut Parser<'_>, depth: u8) -> Option<CalcVal> {
    match parser.next().ok()?.clone() {
        Token::Number { value, .. } => Some(CalcVal {
            value,
            is_length: false,
        }),
        Token::Dimension { value, unit, .. } => {
            let deg = if unit.eq_ignore_ascii_case("deg") {
                value
            } else if unit.eq_ignore_ascii_case("rad") {
                value.to_degrees()
            } else if unit.eq_ignore_ascii_case("turn") {
                value * 360.0
            } else if unit.eq_ignore_ascii_case("grad") {
                value * 0.9
            } else {
                return None;
            };
            Some(CalcVal {
                value: deg,
                is_length: true,
            })
        }
        Token::ParenthesisBlock => parser
            .parse_nested_block(|nested| -> Result<CalcVal, ParseError<()>> {
                let v = parse_calc_angle_sum(nested, depth + 1)
                    .ok_or_else(ParseError::unexpected_token)?;
                nested.skip_whitespace();
                if !nested.is_exhausted() {
                    return Err(ParseError::unexpected_token());
                }
                Ok(v)
            })
            .ok(),
        Token::Function(name) if name.eq_ignore_ascii_case("calc") => parser
            .parse_nested_block(|nested| -> Result<CalcVal, ParseError<()>> {
                let v = parse_calc_angle_sum(nested, depth + 1)
                    .ok_or_else(ParseError::unexpected_token)?;
                nested.skip_whitespace();
                if !nested.is_exhausted() {
                    return Err(ParseError::unexpected_token());
                }
                Ok(v)
            })
            .ok(),
        _ => None,
    }
}

fn parse_calc_sum(
    parser: &mut Parser<'_>,
    percent_base: Option<f32>,
    used_pct: &mut bool,
    depth: u8,
) -> Option<CalcVal> {
    if depth > 16 {
        return None;
    }
    let mut acc = parse_calc_product(parser, percent_base, used_pct, depth)?;
    loop {
        let state = parser.state();
        let mut saw_ws_before = false;
        loop {
            let ws_state = parser.state();
            if matches!(parser.next_including_whitespace(), Ok(Token::WhiteSpace(_))) {
                saw_ws_before = true;
            } else {
                parser.reset(&ws_state);
                break;
            }
        }
        let op = match parser.next_including_whitespace() {
            Ok(Token::Delim('+')) => '+',
            Ok(Token::Delim('-')) => '-',
            _ => {
                parser.reset(&state);
                break;
            }
        };
        // Per CSS Values 4, `+` and `-` in `calc()` require whitespace on both sides.
        if !saw_ws_before || !matches!(parser.next_including_whitespace(), Ok(Token::WhiteSpace(_)))
        {
            return None;
        }
        let rhs = parse_calc_product(parser, percent_base, used_pct, depth)?;
        if acc.is_length != rhs.is_length {
            return None;
        }
        if op == '+' {
            acc.value += rhs.value;
        } else {
            acc.value -= rhs.value;
        }
    }
    acc.value.is_finite().then_some(acc)
}

fn parse_calc_product(
    parser: &mut Parser<'_>,
    percent_base: Option<f32>,
    used_pct: &mut bool,
    depth: u8,
) -> Option<CalcVal> {
    let mut acc = parse_calc_atom(parser, percent_base, used_pct, depth)?;
    loop {
        let state = parser.state();
        match parser.next() {
            Ok(Token::Delim('*')) => {
                let rhs = parse_calc_atom(parser, percent_base, used_pct, depth)?;
                // Per CSS Values 4, at least one operand of `*` must be a unitless number.
                if acc.is_length && rhs.is_length {
                    return None;
                }
                acc = CalcVal {
                    value: acc.value * rhs.value,
                    is_length: acc.is_length || rhs.is_length,
                };
            }
            Ok(Token::Delim('/')) => {
                let rhs = parse_calc_atom(parser, percent_base, used_pct, depth)?;
                // Per CSS Values 4: `length / number -> length`, `length / length -> number`,
                // `number / number -> number`; `number / length` and zero divisor are invalid.
                if rhs.value == 0.0 || (!acc.is_length && rhs.is_length) {
                    return None;
                }
                acc = CalcVal {
                    value: acc.value / rhs.value,
                    is_length: acc.is_length && !rhs.is_length,
                };
            }
            _ => {
                parser.reset(&state);
                break;
            }
        }
    }
    acc.value.is_finite().then_some(acc)
}

fn parse_calc_atom(
    parser: &mut Parser<'_>,
    percent_base: Option<f32>,
    used_pct: &mut bool,
    depth: u8,
) -> Option<CalcVal> {
    if depth > 16 {
        return None;
    }
    match parser.next().ok()?.clone() {
        Token::Number { value, .. } => value.is_finite().then_some(CalcVal {
            value,
            is_length: false,
        }),
        Token::Percentage { unit_value, .. } => {
            let base = percent_base?;
            *used_pct = true;
            let v = unit_value * base;
            v.is_finite().then_some(CalcVal {
                value: v,
                is_length: true,
            })
        }
        Token::Dimension { value, unit, .. } => {
            let factor = if unit.eq_ignore_ascii_case("px") {
                1.0_f32
            } else if unit.eq_ignore_ascii_case("pt") {
                96.0 / 72.0
            } else if unit.eq_ignore_ascii_case("pc") {
                16.0
            } else if unit.eq_ignore_ascii_case("in") {
                96.0
            } else if unit.eq_ignore_ascii_case("cm") {
                96.0 / 2.54
            } else if unit.eq_ignore_ascii_case("mm") {
                96.0 / 25.4
            } else if unit.eq_ignore_ascii_case("q") {
                96.0 / 101.6
            } else {
                return None;
            };
            let v = value * factor;
            v.is_finite().then_some(CalcVal {
                value: v,
                is_length: true,
            })
        }
        Token::ParenthesisBlock => parser
            .parse_nested_block(|nested| -> Result<CalcVal, ParseError<()>> {
                parse_calc_sum(nested, percent_base, used_pct, depth + 1)
                    .ok_or_else(ParseError::unexpected_token)
            })
            .ok(),
        Token::Function(ref name) if name.eq_ignore_ascii_case("calc") => parser
            .parse_nested_block(|nested| -> Result<CalcVal, ParseError<()>> {
                parse_calc_sum(nested, percent_base, used_pct, depth + 1)
                    .ok_or_else(ParseError::unexpected_token)
            })
            .ok(),
        _ => None,
    }
}

/// Parses `@namespace [prefix] ("uri" | url("uri") | url(uri));`.
pub(crate) fn parse_namespace_rule(at_name: &str, prelude: &str) -> Option<(Option<String>, String)> {
    if !at_name.eq_ignore_ascii_case("namespace") {
        return None;
    }
    let mut parser = Parser::new(prelude);
    let mut prefix: Option<String> = None;
    let first = parser.next().ok()?.clone();
    let uri = match first {
        Token::QuotedString(s) | Token::UnquotedUrl(s) => s.as_ref().to_owned(),
        Token::Function(ref f) if f.eq_ignore_ascii_case("url") => parser
            .parse_nested_block(|nested| -> Result<String, ParseError<()>> {
                match nested.next() {
                    Ok(Token::QuotedString(s)) => Ok(s.as_ref().to_owned()),
                    _ => Err(ParseError::unexpected_token()),
                }
            })
            .ok()?,
        Token::Ident(p) => {
            prefix = Some(p.as_ref().to_owned());
            match parser.next().ok()?.clone() {
                Token::QuotedString(s) | Token::UnquotedUrl(s) => s.as_ref().to_owned(),
                Token::Function(ref f) if f.eq_ignore_ascii_case("url") => parser
                    .parse_nested_block(|nested| -> Result<String, ParseError<()>> {
                        match nested.next() {
                            Ok(Token::QuotedString(s)) => Ok(s.as_ref().to_owned()),
                            _ => Err(ParseError::unexpected_token()),
                        }
                    })
                    .ok()?,
                _ => return None,
            }
        }
        _ => return None,
    };
    if !parser.is_exhausted() {
        return None;
    }
    Some((prefix, uri))
}

/// Token emitted by `tokenize_css_shorthand`, preserving the distinction between
/// CSS identifiers (which can be keywords like `none`/`linear`) and quoted strings
/// (which are always literal names such as `@keyframes "fade"`).
pub(crate) enum CssShorthandToken {
    Ident(String),
    QuotedString(String),
    Raw(String),
}

/// Tokenizes a single CSS shorthand segment (e.g. `animation: "fade"/*c*/ 1s linear`)
/// using `cssparser`, stripping comments and decoding identifier/string escapes.
pub(crate) fn tokenize_css_shorthand(raw: &str) -> Vec<CssShorthandToken> {
    let mut out = Vec::new();
    let mut parser = Parser::new(raw);
    loop {
        parser.skip_whitespace();
        let start = parser.position();
        match parser.next() {
            Ok(Token::Ident(s)) => out.push(CssShorthandToken::Ident(s.as_ref().to_owned())),
            Ok(Token::QuotedString(s)) => {
                out.push(CssShorthandToken::QuotedString(s.as_ref().to_owned()))
            }
            Ok(
                Token::Function(_)
                | Token::ParenthesisBlock
                | Token::SquareBracketBlock
                | Token::CurlyBracketBlock,
            ) => {
                let _ = parser.parse_nested_block(|nested| -> Result<(), ParseError<()>> {
                    while nested.next().is_ok() {}
                    Ok(())
                });
                let slice = strip_css_comments_preserve_quotes(parser.slice_from(start));
                out.push(CssShorthandToken::Raw(slice.trim().to_owned()));
            }
            Ok(_) => {
                let slice = parser.slice_from(start).trim();
                if !slice.is_empty() {
                    out.push(CssShorthandToken::Raw(slice.to_owned()));
                }
            }
            Err(_) => break,
        }
    }
    out
}

/// Parsed `animation-name` value preserving the CSS Animations distinction between
/// the unquoted `none` keyword and a quoted `@keyframes "none"` string name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CssAnimName {
    None,
    Named(String),
}

fn is_forbidden_keyframes_ident(s: &str) -> bool {
    s.eq_ignore_ascii_case("none")
        || s.eq_ignore_ascii_case("initial")
        || s.eq_ignore_ascii_case("inherit")
        || s.eq_ignore_ascii_case("unset")
        || s.eq_ignore_ascii_case("revert")
        || s.eq_ignore_ascii_case("revert-layer")
        || s.eq_ignore_ascii_case("default")
}

/// Decodes a single `animation-name` item (`Ident` or `QuotedString`, with CSS escapes
/// decoded and comments stripped), keeping unquoted `none` distinct from `"none"`.
pub(crate) fn parse_animation_name_token(raw: &str) -> Option<CssAnimName> {
    let mut parser = Parser::new(raw);
    let name = match parser.next().ok()? {
        Token::Ident(s) if !s.is_empty() => {
            if s.eq_ignore_ascii_case("none") {
                CssAnimName::None
            } else if is_forbidden_keyframes_ident(s.as_ref()) {
                return None;
            } else {
                CssAnimName::Named(s.as_ref().to_owned())
            }
        }
        Token::QuotedString(s) => CssAnimName::Named(s.as_ref().to_owned()),
        _ => return None,
    };
    parser.is_exhausted().then_some(name)
}

#[inline]
fn trim_css_ws(s: &str) -> &str {
    let s = s.trim_start_matches([' ', '\t', '\n', '\r', '\x0C']);
    let mut end = s.len();
    let bytes = s.as_bytes();
    while end > 0 && matches!(bytes[end - 1], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C') {
        let mut bs = 0usize;
        let mut k = end - 1;
        while k > 0 && bytes[k - 1] == b'\\' {
            bs += 1;
            k -= 1;
        }
        if bs % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &s[..end]
}

/// Splits a comma-separated CSS selector list using `cssparser`, respecting comments,
/// quoted strings, escapes, `(...)`, and `[...]`.
pub(crate) fn split_css_selector_list(sel_raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut parser = Parser::new(sel_raw);
    parser.skip_whitespace();
    let mut seg_start = parser.position();
    let mut seg_end = seg_start;
    loop {
        match parser.next() {
            Ok(Token::Comma) => {
                let piece = trim_css_ws(parser.slice(seg_start..seg_end));
                if !piece.is_empty() {
                    out.push(piece);
                }
                parser.skip_whitespace();
                seg_start = parser.position();
                seg_end = seg_start;
            }
            Ok(
                Token::Function(_)
                | Token::ParenthesisBlock
                | Token::SquareBracketBlock
                | Token::CurlyBracketBlock,
            ) => {
                let _ = parser.parse_nested_block(|nested| -> Result<(), ParseError<()>> {
                    while nested.next().is_ok() {}
                    Ok(())
                });
                seg_end = parser.position();
            }
            Ok(_) => {
                seg_end = parser.position();
            }
            Err(_) => break,
        }
    }
    let last = trim_css_ws(parser.slice(seg_start..seg_end));
    if !last.is_empty() {
        out.push(last);
    }
    out
}

/// A parsed CSS declaration from a rule body or inline `style` attribute.
pub(crate) struct CssDecl<'i> {
    /// Decoded property name: case-preserved for `--custom` properties,
    /// ASCII-lowercased for standard properties.
    pub name: String,
    /// Raw declaration value slice with leading/trailing comments and `!important` stripped.
    pub value: &'i str,
    /// Whether `!important` was present.
    pub important: bool,
    /// Raw declaration slice (excluding trailing `;`), suitable for pass-through serialization.
    pub raw: &'i str,
}

fn consume_one_component(input: &mut Parser<'_>) -> Result<SourcePosition, BasicParseError> {
    match input.next() {
        Ok(
            Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock,
        ) => {
            let _ = input.parse_nested_block(|nested| -> Result<(), ParseError<()>> {
                while nested.next().is_ok() {}
                Ok(())
            });
            Ok(input.position())
        }
        Ok(_) => Ok(input.position()),
        Err(e) => Err(e),
    }
}

struct CssDeclListParser;

impl<'i> DeclarationParser<'i> for CssDeclListParser {
    type Declaration = CssDecl<'i>;
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        declaration_start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<Self::Error>> {
        let prop = if name.starts_with("--") {
            name.as_ref().to_owned()
        } else {
            name.as_ref().to_ascii_lowercase()
        };
        input.skip_whitespace();
        let val_start = input.position();
        let mut val_end = val_start;
        let mut important = false;
        let mut raw_end = val_start;
        loop {
            let state = input.state();
            if input.try_parse(parse_important).is_ok() && input.is_exhausted() {
                important = true;
                raw_end = input.position();
                break;
            }
            input.reset(&state);
            match consume_one_component(input) {
                Ok(pos) => {
                    val_end = pos;
                    raw_end = pos;
                }
                Err(_) => break,
            }
        }
        let value = trim_css_ws(input.slice(val_start..val_end));
        let raw = trim_css_ws(input.slice(declaration_start.position()..raw_end));
        Ok(CssDecl {
            name: prop,
            value,
            important,
            raw,
        })
    }
}

impl<'i> AtRuleParser<'i> for CssDeclListParser {
    type Prelude = ();
    type AtRule = CssDecl<'i>;
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for CssDeclListParser {
    type Prelude = ();
    type QualifiedRule = CssDecl<'i>;
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, CssDecl<'i>, ()> for CssDeclListParser {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

/// Parses a CSS declaration list (inline `style` attribute or rule body) with `cssparser`.
///
/// Property names have CSS escapes decoded; `--custom` properties preserve case while
/// standard properties are ASCII-lowercased.
pub(crate) fn parse_css_decls<'i>(raw: &'i str) -> Vec<CssDecl<'i>> {
    let mut parser = Parser::new(raw);
    let mut decl_parser = CssDeclListParser;
    let body = RuleBodyParser::new(&mut parser, &mut decl_parser);
    body.filter_map(Result::ok).collect()
}

/// Iterates parsed CSS declarations `(normalized_prop, value, important)` for non-empty values.
pub(crate) fn for_each_parsed_decl<'i>(raw: &'i str, mut cb: impl FnMut(&str, &'i str, bool)) {
    for decl in parse_css_decls(raw) {
        if !decl.name.is_empty() && !decl.value.is_empty() {
            cb(&decl.name, decl.value, decl.important);
        }
    }
}

/// Decodes a single CSS identifier (including backslash/hex escapes) using `cssparser`.
pub(crate) fn decode_css_ident(raw: &str) -> String {
    let mut parser = Parser::new(raw);
    if let Ok(ident) = parser.expect_ident().map(|s| s.as_ref().to_owned())
        && parser.is_exhausted()
    {
        return ident;
    }
    raw.trim().to_owned()
}

/// Trims leading and trailing CSS whitespace and `/* ... */` comments using `cssparser`.
pub(crate) fn trim_css_comments_and_ws(raw: &str) -> &str {
    if !raw.contains("/*") {
        return raw.trim();
    }
    let mut parser = Parser::new(raw);
    parser.skip_whitespace();
    let start = parser.position();
    let mut end = start;
    while let Ok(pos) = consume_one_component(&mut parser) {
        end = pos;
    }
    parser.slice(start..end).trim()
}

/// Strips `/* ... */` comments outside quoted strings iteratively in O(N) time and O(1) stack.
pub(crate) fn strip_css_comments_preserve_quotes(raw: &str) -> Cow<'_, str> {
    if !raw.contains("/*") {
        return Cow::Borrowed(raw);
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    let mut copied = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let q = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next_len = raw[i + 1..].chars().next().map_or(1, char::len_utf8);
                    i += 1 + next_len;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            let next_len = raw[i + 1..].chars().next().map_or(1, char::len_utf8);
            i += 1 + next_len;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let prev_byte = out.as_bytes().last().copied().or_else(|| {
                if i > copied {
                    Some(bytes[i - 1])
                } else {
                    None
                }
            });
            out.push_str(&raw[copied..i]);
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            let next_byte = bytes.get(i).copied();
            let is_sep = |c: u8| {
                c.is_ascii_whitespace()
                    || matches!(c, b'(' | b')' | b',' | b';' | b':' | b'{' | b'}' | b'[' | b']')
            };
            if let (Some(a), Some(c)) = (prev_byte, next_byte)
                && !is_sep(a)
                && !is_sep(c)
            {
                out.push(' ');
            }
            copied = i;
            continue;
        }
        i += 1;
    }
    if copied == 0 {
        return Cow::Borrowed(raw);
    }
    out.push_str(&raw[copied..]);
    Cow::Owned(out)
}

/// Splits a CSS value into `(value_without_important, is_important)` using `cssparser`.
pub(crate) fn split_important(raw: &str) -> (&str, bool) {
    let mut parser = Parser::new(raw);
    parser.skip_whitespace();
    let start = parser.position();
    let mut end = start;
    loop {
        let state = parser.state();
        if parser.try_parse(parse_important).is_ok() && parser.is_exhausted() {
            return (parser.slice(start..end).trim(), true);
        }
        parser.reset(&state);
        match consume_one_component(&mut parser) {
            Ok(pos) => end = pos,
            Err(_) => break,
        }
    }
    (parser.slice(start..end).trim(), false)
}

/// Top-level stylesheet item parsed by `cssparser::StyleSheetParser`.
pub(crate) enum CssSheetItem<'i> {
    QualifiedRule {
        prelude: &'i str,
        body: &'i str,
    },
    AtRule {
        name: String,
        prelude: &'i str,
        block: Option<&'i str>,
    },
}

struct SheetRuleParser;

impl<'i> QualifiedRuleParser<'i> for SheetRuleParser {
    type Prelude = &'i str;
    type QualifiedRule = CssSheetItem<'i>;
    type Error = ();

    fn parse_prelude(
        &mut self,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, ParseError<Self::Error>> {
        input.skip_whitespace();
        let start = input.position();
        let mut end = start;
        while let Ok(pos) = consume_one_component(input) {
            end = pos;
        }
        Ok(trim_css_ws(input.slice(start..end)))
    }

    fn parse_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::QualifiedRule, ParseError<Self::Error>> {
        let start = input.position();
        while consume_one_component(input).is_ok() {}
        let body = input.slice_from(start);
        Ok(CssSheetItem::QualifiedRule { prelude, body })
    }
}

impl<'i> AtRuleParser<'i> for SheetRuleParser {
    type Prelude = (String, &'i str);
    type AtRule = CssSheetItem<'i>;
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, ParseError<Self::Error>> {
        input.skip_whitespace();
        let start = input.position();
        let mut end = start;
        while let Ok(pos) = consume_one_component(input) {
            end = pos;
        }
        Ok((name.as_ref().to_owned(), trim_css_ws(input.slice(start..end))))
    }

    fn rule_without_block(
        &mut self,
        (name, prelude): Self::Prelude,
        _start: &ParserState,
    ) -> Result<Self::AtRule, ()> {
        Ok(CssSheetItem::AtRule {
            name,
            prelude,
            block: None,
        })
    }

    fn parse_block(
        &mut self,
        (name, prelude): Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::AtRule, ParseError<Self::Error>> {
        let start = input.position();
        while consume_one_component(input).is_ok() {}
        let body = input.slice_from(start);
        Ok(CssSheetItem::AtRule {
            name,
            prelude,
            block: Some(body),
        })
    }
}

/// Parses a CSS stylesheet into qualified rules and at-rules using `cssparser`.
pub(crate) fn parse_stylesheet_items<'i>(css: &'i str) -> Vec<CssSheetItem<'i>> {
    let mut parser = Parser::new(css);
    let mut rule_parser = SheetRuleParser;
    StyleSheetParser::new(&mut parser, &mut rule_parser)
        .filter_map(Result::ok)
        .collect()
}

/// Extracts the decoded `@keyframes` animation name from an at-rule's name + prelude.
pub(crate) fn keyframes_rule_name(at_name: &str, prelude: &str) -> Option<String> {
    if !(at_name.eq_ignore_ascii_case("keyframes")
        || at_name.eq_ignore_ascii_case("-webkit-keyframes")
        || at_name.eq_ignore_ascii_case("-moz-keyframes"))
    {
        return None;
    }
    let mut parser = Parser::new(prelude);
    let name = match parser.next() {
        Ok(Token::Ident(s)) if !s.is_empty() && !is_forbidden_keyframes_ident(s.as_ref()) => {
            s.as_ref().to_owned()
        }
        Ok(Token::QuotedString(s)) => s.as_ref().to_owned(),
        _ => return None,
    };
    parser.skip_whitespace();
    if !parser.is_exhausted() {
        return None;
    }
    Some(name)
}

/// Checks whether a CSS stylesheet (including nested `@media`/`@supports`/`@layer` blocks)
/// declares any property matching `predicate` (with CSS escapes decoded).
pub(crate) fn style_text_declares_any_prop(
    css: &str,
    predicate: &impl Fn(&str) -> bool,
) -> bool {
    style_text_declares_any_prop_depth(css, predicate, 0)
}

fn style_text_declares_any_prop_depth(
    css: &str,
    predicate: &impl Fn(&str) -> bool,
    depth: usize,
) -> bool {
    if depth >= MAX_CSS_NESTING_DEPTH {
        return false;
    }
    for item in parse_stylesheet_items(css) {
        match item {
            CssSheetItem::QualifiedRule { body, .. } => {
                if parse_css_decls(body).iter().any(|d| predicate(&d.name)) {
                    return true;
                }
            }
            CssSheetItem::AtRule {
                name,
                block: Some(block),
                ..
            } if (is_grouping_at_rule(&name) || name.eq_ignore_ascii_case("keyframes")
                || name.eq_ignore_ascii_case("-webkit-keyframes")
                || name.eq_ignore_ascii_case("-moz-keyframes"))
                && style_text_declares_any_prop_depth(block, predicate, depth + 1) => {
                    return true;
                }
            _ => {}
        }
    }
    false
}

/// Removes `!important` strictly from declarations whose decoded property name satisfies
/// `should_strip`, preserving CSS comments, quoted strings, and formatting verbatim.
pub(crate) fn strip_important_from_style_text_for(
    css: &str,
    should_strip: impl Fn(&str) -> bool,
) -> String {
    let mut out = String::with_capacity(css.len());
    let mut parser = Parser::new(css);
    strip_important_in_block(&mut parser, &should_strip, false, 0, &mut out);
    out
}

fn strip_important_in_block(
    parser: &mut Parser<'_>,
    should_strip: &impl Fn(&str) -> bool,
    in_decl_block: bool,
    depth: usize,
    out: &mut String,
) {
    if depth >= MAX_CSS_NESTING_DEPTH {
        let start = parser.position();
        while parser.next_including_whitespace_and_comments().is_ok() {}
        out.push_str(parser.slice_from(start));
        return;
    }
    let mut expecting_prop = in_decl_block;
    let mut in_value = false;
    let mut strip_this_decl = false;
    let mut saw_rule_list_at_rule = false;

    loop {
        let tok_start = parser.position();
        let tok = match parser.next_including_whitespace_and_comments() {
            Ok(t) => t.clone(),
            Err(_) => break,
        };

        if in_decl_block
            && in_value
            && strip_this_decl
            && matches!(tok, Token::Delim('!'))
            && parser
                .try_parse(|p| -> Result<(), ()> {
                    p.expect_ident_matching("important").map_err(|_| ())?;
                    let after_imp = p.state();
                    let at_decl_end = matches!(p.next(), Err(_) | Ok(Token::Semicolon));
                    p.reset(&after_imp);
                    if at_decl_end { Ok(()) } else { Err(()) }
                })
                .is_ok()
        {
            continue;
        }

        match tok {
            Token::WhiteSpace(_) | Token::Comment(_) => {
                out.push_str(parser.slice_from(tok_start));
            }
            Token::AtKeyword(ref kw) if !in_decl_block => {
                saw_rule_list_at_rule = is_grouping_at_rule(kw.as_ref())
                    || kw.eq_ignore_ascii_case("keyframes")
                    || kw.eq_ignore_ascii_case("-webkit-keyframes");
                out.push_str(parser.slice_from(tok_start));
            }
            Token::Semicolon if in_decl_block => {
                out.push_str(parser.slice_from(tok_start));
                expecting_prop = true;
                in_value = false;
                strip_this_decl = false;
            }
            Token::Semicolon if !in_decl_block => {
                out.push_str(parser.slice_from(tok_start));
                saw_rule_list_at_rule = false;
            }
            Token::Colon if in_decl_block && !in_value => {
                out.push_str(parser.slice_from(tok_start));
                in_value = true;
                expecting_prop = false;
            }
            Token::Ident(ref ident) if in_decl_block && expecting_prop => {
                strip_this_decl = should_strip(ident.as_ref());
                expecting_prop = false;
                out.push_str(parser.slice_from(tok_start));
            }
            Token::CurlyBracketBlock => {
                out.push_str(parser.slice_from(tok_start));
                if in_decl_block && in_value {
                    // Curly block inside a property value (e.g. custom property `--data:{...}`):
                    // preserve verbatim without stripping nested `!important`.
                    let _ = parser.parse_nested_block(|nested| -> Result<(), ParseError<()>> {
                        let start = nested.position();
                        while nested.next_including_whitespace_and_comments().is_ok() {}
                        out.push_str(nested.slice_from(start));
                        Ok(())
                    });
                    out.push('}');
                } else {
                    let child_in_decl = !saw_rule_list_at_rule;
                    saw_rule_list_at_rule = false;
                    let _ = parser.parse_nested_block(|nested| -> Result<(), ParseError<()>> {
                        strip_important_in_block(
                            nested,
                            should_strip,
                            child_in_decl,
                            depth + 1,
                            out,
                        );
                        Ok(())
                    });
                    out.push('}');
                    if in_decl_block {
                        expecting_prop = true;
                        in_value = false;
                        strip_this_decl = false;
                    }
                }
            }
            Token::ParenthesisBlock | Token::Function(_) | Token::SquareBracketBlock => {
                let open_slice = parser.slice_from(tok_start);
                out.push_str(open_slice);
                let close = match open_slice.as_bytes().last() {
                    Some(b'(') => ")",
                    Some(b'[') => "]",
                    _ => "",
                };
                let _ = parser.parse_nested_block(|nested| -> Result<(), ParseError<()>> {
                    strip_important_in_block(nested, should_strip, false, depth + 1, out);
                    Ok(())
                });
                out.push_str(close);
            }
            _ => {
                if in_decl_block && expecting_prop {
                    expecting_prop = false;
                    strip_this_decl = false;
                }
                out.push_str(parser.slice_from(tok_start));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_handles_escapes_namespaces_and_pseudo_classes() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">
            <g class="box" data-key="a.b">
                <path id="a.b" class="c-1" xlink:href="#t" stop-color="RED"/>
                <circle class="c-2"/>
            </g>
        </svg>"##;
        let doc = roxmltree::Document::parse(svg).unwrap();
        let path = doc.descendants().find(|n| n.has_tag_name("path")).unwrap();
        let circle = doc.descendants().find(|n| n.has_tag_name("circle")).unwrap();

        let mut ns = CssNamespaces::default();
        ns.prefixes
            .insert("xl".to_owned(), "http://www.w3.org/1999/xlink".to_owned());
        ns.prefixes
            .insert("xlink".to_owned(), "urn:other".to_owned());

        assert_eq!(selector_specificity_if_matches_ns(r##"#a\2e b"##, path, None), Some((1, 0, 0)));
        assert_eq!(selector_specificity_if_matches_ns(r##".c\-1"##, path, None), Some((0, 1, 0)));
        // R40-06: SVG/XML tag names are case-sensitive.
        assert!(selector_specificity_if_matches_ns("PATH", path, None).is_none());
        // R40-07: `@namespace` matches strictly by URI, not XML prefix.
        assert_eq!(
            selector_specificity_if_matches_ns(r##"g[data-key=a\2e b i] > path[xl|href="#t"]"##, path, Some(&ns)),
            Some((0, 2, 2))
        );
        assert!(selector_specificity_if_matches_ns(r##"path[xlink|href="#t"]"##, path, Some(&ns)).is_none());
        assert_eq!(
            selector_specificity_if_matches_ns(r##"[*|href="#t"][stop\-color="red" i]"##, path, None),
            Some((0, 2, 0))
        );
        assert_eq!(
            selector_specificity_if_matches_ns(r##":is(path, rect):first-child"##, path, None),
            Some((0, 1, 1))
        );
        assert_eq!(
            selector_specificity_if_matches_ns(r##":where(path):not(.c-2)"##, path, None),
            Some((0, 1, 0))
        );
        assert_eq!(
            selector_specificity_if_matches_ns(r##"path + circle:nth-child(2)"##, circle, None),
            Some((0, 1, 2))
        );
        assert!(selector_specificity_if_matches_ns("path:hover", path, None).is_none());
        assert_eq!(
            selector_specificity_if_matches_hover_ns("path:hover", path, None),
            Some((0, 1, 1))
        );
        assert!(selector_is_positional_ns("path + circle", None));
        assert!(selector_is_positional_ns("circle:nth-child(2)", None));
        assert!(!selector_is_positional_ns("g > path.c-1", None));
    }

    #[test]
    fn decl_parser_decodes_escapes_preserves_custom_prop_case_and_important() {
        let decls = parse_css_decls(r##"c\6flor: /* hi */ blue !important; --Ink: #123; f\69ll: red;"##);
        assert_eq!(decls.len(), 3);
        assert_eq!(decls[0].name, "color");
        assert_eq!(decls[0].value, "blue");
        assert!(decls[0].important);
        assert_eq!(decls[1].name, "--Ink");
        assert_eq!(decls[1].value, "#123");
        assert!(!decls[1].important);
        assert_eq!(decls[2].name, "fill");
        assert_eq!(decls[2].value, "red");
        assert!(!decls[2].important);
    }

    #[test]
    fn selector_mentions_attr_handles_escapes_namespaces_and_nested_at_rules() {
        assert!(selector_mentions_attr_ns(r##"stop[stop\-color^="#"]"##, "stop-color", None));
        // Self-review: `{}` inside a quoted attribute selector must not misroute to stylesheet parser.
        assert!(selector_mentions_attr_ns(r##"rect[data-json="{}"][style]"##, "style", None));
        assert!(stylesheet_mentions_attr(
            r##"@media all { stop[|stop\2d color] { stop-opacity: 0 } }"##,
            "stop-color"
        ));
        assert!(!stylesheet_mentions_attr(
            r##"path { content: "[stop-color]"; /* [stop-color] */ }"##,
            "stop-color"
        ));
        // R41-05 & R41-06: Case-sensitive XML attr names and fallback draining on `[attr="val"]`.
        assert!(!selector_mentions_attr_ns(r##"[STYLE]"##, "style", None));
        assert!(selector_mentions_attr_ns(r##"s|path[pathLength="1"]"##, "pathLength", None));
        assert!(!selector_mentions_attr_ns(r##"s|path[pathlength="1"]"##, "pathLength", None));
        // R42-04: Explicit custom namespace `[x|style]` does not match unprefixed `style`.
        assert!(!stylesheet_mentions_attr(
            r##"@namespace x "urn:custom"; [x|style] { fill: red }"##,
            "style"
        ));
        // R44: Linear `:is()` traversal and per-branch `in_non_subject` isolation.
        assert!(!selector_has_unsafe_attr_context_ns(
            ":is(g path, path[pathLength])",
            "pathLength",
            None
        ));
        assert!(selector_has_unsafe_attr_context_ns(
            ":is(g[pathLength] path, rect)",
            "pathLength",
            None
        ));
        assert!(selector_has_unsafe_attr_context_ns(
            "path:not([pathLength])",
            "pathLength",
            None
        ));
        let mut nested = "path[pathLength]".to_owned();
        for _ in 0..32 {
            nested = format!(":is({nested})");
        }
        assert!(!selector_has_unsafe_attr_context_ns(&nested, "pathLength", None));
    }

    #[test]
    fn strip_important_preserves_comments_and_handles_escaped_prop() {
        let css = r##"/* !important */ path { f\69ll: red !important; stop-color: blue !important; content: "!important"; }"##;
        let out = strip_important_from_style_text_for(css, |p| p.eq_ignore_ascii_case("fill"));
        assert!(out.contains("/* !important */"));
        assert!(out.contains(r##"f\69ll: red "##));
        assert!(!out.contains(r##"f\69ll: red !important"##));
        assert!(out.contains("stop-color: blue !important"));
        assert!(out.contains(r##"content: "!important""##));
    }
}
