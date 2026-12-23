//! Linear, zero-recursion Event -> flat `CstData` builder with exact trivia placement.
use crate::{CstData, Node, Rule, Span, Token};

#[derive(Debug, Clone, Copy)]
pub(crate) struct Checkpoint(pub(crate) usize);

#[derive(Debug, Clone, Copy)]
pub(crate) enum Event {
    Start {
        kind: Rule,
        forward_parent: Option<usize>,
    },
    Token {
        index: usize,
        override_kind: Option<Token>,
    },
    Finish,
    Tombstone,
}

#[derive(Default)]
pub(crate) struct EventBuilder {
    events: Vec<Event>,
}

impl EventBuilder {
    pub(crate) fn new() -> Self {
        Self { events: Vec::new() }
    }

    pub(crate) fn checkpoint(&self) -> Checkpoint {
        Checkpoint(self.events.len())
    }

    /// Reserve a start slot; fill it later with `complete_at`.
    pub(crate) fn start_placeholder(&mut self) -> Checkpoint {
        let pos = self.events.len();
        self.events.push(Event::Tombstone);
        Checkpoint(pos)
    }

    pub(crate) fn start(&mut self, kind: Rule) -> Checkpoint {
        let pos = self.events.len();
        self.events.push(Event::Start {
            kind,
            forward_parent: None,
        });
        Checkpoint(pos)
    }

    pub(crate) fn complete_at(&mut self, cp: Checkpoint, kind: Rule) {
        self.events[cp.0] = Event::Start {
            kind,
            forward_parent: None,
        };
    }

    /// Wrap everything starting at `cp` in a new parent `Rule` in **O(1)**.
    /// Returns the new outer `Checkpoint` so chains like `1 + 2 + 3 + ...` stay O(N).
    pub(crate) fn start_at(&mut self, cp: Checkpoint, kind: Rule) -> Checkpoint {
        let parent_pos = self.events.len();
        self.events.push(Event::Start {
            kind,
            forward_parent: None,
        });
        match &mut self.events[cp.0] {
            Event::Start { forward_parent, .. } => {
                debug_assert!(forward_parent.is_none());
                *forward_parent = Some(parent_pos);
            }
            Event::Tombstone => {
                // First wrap on a reserved placeholder slot.
                self.events[cp.0] = Event::Start {
                    kind,
                    forward_parent: None,
                };
                self.events.pop();
                return cp;
            }
            other => unreachable!("start_at on non-Start event: {other:?}"),
        }
        Checkpoint(parent_pos)
    }

    pub(crate) fn token(&mut self, index: usize) {
        self.events.push(Event::Token {
            index,
            override_kind: None,
        });
    }

    pub(crate) fn token_as(&mut self, index: usize, kind: Token) {
        self.events.push(Event::Token {
            index,
            override_kind: Some(kind),
        });
    }

    pub(crate) fn finish(&mut self) {
        self.events.push(Event::Finish);
    }

    pub(crate) fn finish_build(
        mut self,
        tokens: Vec<Token>,
        spans: Vec<Span>,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Option<CstData> {
        let mut nodes: Vec<Node> = Vec::with_capacity(tokens.len() + self.events.len() / 2);
        let mut open: Vec<(usize, Rule)> = Vec::new();
        let mut pending_starts: Vec<Rule> = Vec::new();
        let mut chain: Vec<Rule> = Vec::new();
        let mut next_tok = 0usize;

        for idx in 0..self.events.len() {
            if idx % 256 == 0 && cancelled() {
                return None;
            }
            match self.events[idx] {
                Event::Start {
                    kind,
                    forward_parent,
                } => {
                    chain.clear();
                    chain.push(kind);
                    let mut fp = forward_parent;
                    let mut step = 0usize;
                    while let Some(parent_idx) = fp {
                        if step % 256 == 0 && cancelled() {
                            return None;
                        }
                        step += 1;
                        let parent = std::mem::replace(&mut self.events[parent_idx], Event::Tombstone);
                        match parent {
                            Event::Start {
                                kind: pk,
                                forward_parent: pfp,
                            } => {
                                chain.push(pk);
                                fp = pfp;
                            }
                            Event::Tombstone => break,
                            other => unreachable!("forward_parent points to {other:?}"),
                        }
                    }
                    // Open outermost parent first.
                    for r in chain.iter().rev().copied() {
                        if r == Rule::Program && open.is_empty() && pending_starts.is_empty() {
                            let id = nodes.len();
                            nodes.push(Node::Rule(r, 0.into()));
                            open.push((id, r));
                        } else {
                            pending_starts.push(r);
                        }
                    }
                }
                Event::Token {
                    index,
                    override_kind,
                } => {
                    // Emit all skipped trivia tokens into the currently open parent rule
                    // before opening any pending child rules.
                    while next_tok < index {
                        let t = tokens[next_tok];
                        if t != Token::EOF {
                            nodes.push(Node::Token(t, next_tok.into()));
                        }
                        next_tok += 1;
                    }
                    for r in pending_starts.drain(..) {
                        let id = nodes.len();
                        nodes.push(Node::Rule(r, 0.into()));
                        open.push((id, r));
                    }
                    let tok = override_kind.unwrap_or(tokens[index]);
                    if tok != Token::EOF {
                        nodes.push(Node::Token(tok, index.into()));
                    }
                    next_tok = index + 1;
                }
                Event::Finish => {
                    if let Some(r) = pending_starts.pop() {
                        // Empty rule (e.g., empty Body inside `{}`).
                        let id = nodes.len();
                        nodes.push(Node::Rule(r, 0.into()));
                        if r == Rule::ModuleBody {
                            while next_tok < tokens.len() {
                                let t = tokens[next_tok];
                                if t != Token::EOF {
                                    nodes.push(Node::Token(t, next_tok.into()));
                                }
                                next_tok += 1;
                            }
                            let len = nodes.len() - id - 1;
                            nodes[id] = Node::Rule(r, len.into());
                        }
                    } else if let Some((id, r)) = open.pop() {
                        let len = nodes.len() - id - 1;
                        nodes[id] = Node::Rule(r, len.into());
                    }
                }
                Event::Tombstone => {}
            }
        }

        // Flush any remaining pending empty rules before trailing EOF trivia.
        for r in pending_starts.drain(..) {
            let id = nodes.len();
            nodes.push(Node::Rule(r, 0.into()));
            let _ = id;
        }
        // Trailing trivia belongs to the root Program.
        while open.len() > 1 {
            let (id, r) = open.pop().expect("open rule");
            let len = nodes.len() - id - 1;
            nodes[id] = Node::Rule(r, len.into());
        }
        while next_tok < tokens.len() {
            let t = tokens[next_tok];
            if t != Token::EOF {
                nodes.push(Node::Token(t, next_tok.into()));
            }
            next_tok += 1;
        }
        while let Some((id, r)) = open.pop() {
            let len = nodes.len() - id - 1;
            nodes[id] = Node::Rule(r, len.into());
        }

        Some(CstData::from_nodes(nodes, spans))
    }
}
