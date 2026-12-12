---
layout: site-doc
title: "A new canvas"
description: "What came over from Emacs, what changed in Rust and Lua, and how Remuda became its own development environment."
article_class: journey
blog_order: 2
---

[Blog](blog.html) / The Unfolding of Remuda · Part 2 of 5
{:.journey-byline}

# A new canvas

Jeongsoo Park · [한국어 원문](https://wiki.wooridle.net/TheUnfoldingOfRemuda){: lang="ko"}
{:.journey-byline}

## Leaving Emacs with something worth keeping

The thing I wanted to take with me was the ability to change the environment while I was using it. I looked at existing multiplexers and considered embedding Guile or JavaScript. I settled on Rust for the terminal and process machinery and Lua for the runtime inside it. Lua had years of use as an embedded language, and I could put hooks and higher-level tools on top of a small set of operations.

The first core work shows up in Git on September 9, 2026. PTY support, a session registry, and the daemon followed, alongside early work on one-line installation and upgrades. At first, adding an orchestration feature often meant going down a layer and building the Lua function it needed.

## A tree and an inbox

Starting over gave me a chance to revisit two assumptions. In Emacs, Butler and Steward were special roles. In Remuda, a session could start another session and become its lead. A member could lead a team of its own. The old arrangement still fit, and I could try others by changing who reported to whom.

I also gave each session an Inbox. A message could arrive, wait, and retain its sender and context while the session carried on with its terminal work. In the old setup I had mostly delivered messages by typing into the target terminal. With an Inbox I could come back later and see what had been asked. I had no idea how much would eventually depend on that distinction.

## Building the tool with the tool

For a while I did my day job in cc-butler and built Remuda alongside it. Terminal code kept me busy. On Windows, ConPTY could wait for a cursor-position response before producing more output. In another case the color disappeared at the screen-capture stage. I could work in Remuda by September 22, even though the display still glitched.

By the end of September I had three teams in Remuda working on Remuda itself. I’d run into something awkward, ask an agent to work on it, and try the result in the place where I’d found the problem. I still had to decide what was worth changing and check the result. Using the tool every day kept giving me concrete places to look.

## Who needs the strongest model?

I tried product owners, team leads, and members. I tried putting stronger models in lead roles, then tried a lighter model as lead with a stronger one available as an adviser. Routing a report and thinking through a difficult design can call for different kinds of attention. Sometimes the person closest to the problem, or the agent closest to it, has the most to contribute.

I could run those experiments in the session tree without changing Remuda’s code. They also made me wary of adding layers for their own sake. A lead can take work off Butler’s hands. A lead can also become another place where a decision waits.

## A read receipt only tells you so much

I’d hand off a task and come back to find that the agent had stopped, misunderstood the finish line, or reported to a lead who hadn’t picked up the next step. A reminder could prompt a session to check its original goal. A reply could attach an answer to the message that prompted it. A read receipt could show that the message had been fetched.

These were different kinds of evidence. A busy terminal could tell me the session was active. To know whether the work was moving, I still had to look at what had changed and compare it with what we’d set out to do.

- [Previous · Standing on the shoulders of others](journey-standing-on-the-shoulders-of-others.html)
- [Next · Across boundaries](journey-across-boundaries.html)
