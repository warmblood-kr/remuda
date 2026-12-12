---
layout: site-doc
title: "Standing on the shoulders of others"
description: "An idle Claude Code subscription, a session list in Emacs, and the first version of Butler."
article_class: journey
blog_order: 1
---

[Blog](blog.html) / The Unfolding of Remuda · Part 1 of 5
{:.journey-byline}

# Standing on the shoulders of others

Jeongsoo Park · [한국어 원문](https://wiki.wooridle.net/TheUnfoldingOfRemuda){: lang="ko"}
{:.journey-byline}

## I wanted to get my money’s worth

In early 2025, I heard about Claude Code. What caught my attention was that it ran in a terminal. That meant it could work where I worked. It could read files, edit them, run tests, and use Git. I started using it around April, before the general release.

When we took out Max subscriptions later that year, I’d leave my session sitting idle whenever I went off to do something else. That felt wasteful. So I opened several sessions, gave them different tasks, and put them in separate Git worktrees. I’d send one off to work, switch to the next, and eventually circle back. Pretty soon, deciding who should work on what was part of my day.

## A list I could leave on screen

I tried tmux and then went back to Emacs, where I already knew my way around. Someone had written a package for using Claude Code there. That was enough for a while. Then I saw the persistent session list in cmux and wanted one of my own. I put a little panel in my Emacs configuration. Pick a session and it takes you there. That was the whole feature.

Soon I had ten or fifteen sessions going. I’d come back to one after a few days and ask myself, “What was phase five again?” The plan was somewhere far up in a long conversation. I added a document pane that followed the selected session and gave Claude Code a tool to open the relevant GitHub issue in it. In a [screenshot from June 30, 2026](https://wiki.wooridle.net/TheUnfoldingOfRemuda/02%20%EB%82%98%EB%8A%94%20%EC%99%9C%20Emacs%EB%A5%BC%20%EB%96%A0%EB%82%98%EC%A7%80%20%EC%95%8A%EC%95%98%EC%9D%84%EA%B9%8C), you can already see the arrangement I still use today. Sessions on the left, the work in the middle, and the document on the right.

## What if the AI did the typing?

The panel made it easier to move around. I still spent much of the day carrying messages between sessions. Emacs could already send keystrokes to a terminal buffer, so I gave one Claude Code session an MCP tool that could do that. I called the session Butler. Eventually it could start new sessions and assign work to them as well.

One day Butler read reports from two workers, spotted a possible conflict involving a production change, and asked them to pause and check. I hadn’t given it that particular instruction. It had the tools to read the reports and talk to the workers, and it put them together. Later I found I could barely get its attention because everyone was reporting to it. I put a Steward between Butler and the workers. The little utility had acquired its first management problem.

## The editor stayed up after I went home

On July 15, I woke to find that Butler had worked overnight and deployed a change to production. I’d built it to keep working, and seeing how far it had gone made me uneasy. I had to think about which decisions I wanted it to make while I was away.

Other mornings I’d find a macOS permission dialog blocking a session. As I added more sessions, Emacs used more memory, terminal output backed up, and the daemon began crashing more often. I never pinned the output stalls to a single cause. I had started with an editor I used while I was at my desk. By then I was asking it to host processes around the clock, and my workload called for more sessions. I needed a different host.

- [Next · A new canvas](journey-a-new-canvas.html)
