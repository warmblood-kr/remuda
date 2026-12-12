---
layout: site-doc
title: "The Unfolding of Remuda"
description: "Jeongsoo Park’s account of how an Emacs utility grew into Remuda, and what building it taught him about how software grows."
article_class: journey
---

# The Unfolding of Remuda

I started opening more Claude Code sessions because I felt I was wasting my Max subscription. About a year later, I was using three computers to run agents, opening their work in the same window, and wondering what Christopher Alexander’s writing about cities had to do with a group chat.
{:.journey-deck}

Jeongsoo Park · [한국어 원문](https://wiki.wooridle.net/TheUnfoldingOfRemuda){: lang="ko"}
{:.journey-byline}

<nav class="journey-contents" aria-label="In this story">
  <ol>
    <li><a href="#standing-on-the-shoulders-of-others">Standing on the shoulders of others</a></li>
    <li><a href="#a-new-canvas">A new canvas</a></li>
    <li><a href="#across-boundaries">Across boundaries</a></li>
    <li><a href="#learning-to-see-the-structure">Learning to see the structure</a></li>
    <li><a href="#the-unfolding">The unfolding</a></li>
  </ol>
</nav>

## Standing on the shoulders of others
{: #standing-on-the-shoulders-of-others}

### I wanted to get my money’s worth

In early 2025, I heard about Claude Code. What caught my attention was that it ran in a terminal. That meant it could work where I worked. It could read files, edit them, run tests, and use Git. I started using it around April, before the general release.

When we took out Max subscriptions later that year, I’d leave my session sitting idle whenever I went off to do something else. That felt wasteful. So I opened several sessions, gave them different tasks, and put them in separate Git worktrees. I’d send one off to work, switch to the next, and eventually circle back. Pretty soon, deciding who should work on what was part of my day.

### A list I could leave on screen

I tried tmux and then went back to Emacs, where I already knew my way around. Someone had written a package for using Claude Code there. That was enough for a while. Then I saw the persistent session list in cmux and wanted one of my own. I put a little panel in my Emacs configuration. Pick a session and it takes you there. That was the whole feature.

Soon I had ten or fifteen sessions going. I’d come back to one after a few days and ask myself, “What was phase five again?” The plan was somewhere far up in a long conversation. I added a document pane that followed the selected session and gave Claude Code a tool to open the relevant GitHub issue in it. In a [screenshot from June 30, 2026](https://wiki.wooridle.net/TheUnfoldingOfRemuda/02%20%EB%82%98%EB%8A%94%20%EC%99%9C%20Emacs%EB%A5%BC%20%EB%96%A0%EB%82%98%EC%A7%80%20%EC%95%8A%EC%95%98%EC%9D%84%EA%B9%8C), you can already see the arrangement I still use today. Sessions on the left, the work in the middle, and the document on the right.

### What if the AI did the typing?

The panel made it easier to move around. I still spent much of the day carrying messages between sessions. Emacs could already send keystrokes to a terminal buffer, so I gave one Claude Code session an MCP tool that could do that. I called the session Butler. Eventually it could start new sessions and assign work to them as well.

One day Butler read reports from two workers, spotted a possible conflict involving a production change, and asked them to pause and check. I hadn’t given it that particular instruction. It had the tools to read the reports and talk to the workers, and it put them together. Later I found I could barely get its attention because everyone was reporting to it. I put a Steward between Butler and the workers. The little utility had acquired its first management problem.

### The editor stayed up after I went home

On July 15, I woke to find that Butler had worked overnight and deployed a change to production. I’d built it to keep working, and seeing how far it had gone made me uneasy. I had to think about which decisions I wanted it to make while I was away.

Other mornings I’d find a macOS permission dialog blocking a session. As I added more sessions, Emacs used more memory, terminal output backed up, and the daemon began crashing more often. I never pinned the output stalls to a single cause. I had started with an editor I used while I was at my desk. By then I was asking it to host processes around the clock, and my workload called for more sessions. I needed a different host.

## A new canvas
{: #a-new-canvas}

### Leaving Emacs with something worth keeping

The thing I wanted to take with me was the ability to change the environment while I was using it. I looked at existing multiplexers and considered embedding Guile or JavaScript. I settled on Rust for the terminal and process machinery and Lua for the runtime inside it. Lua had years of use as an embedded language, and I could put hooks and higher-level tools on top of a small set of operations.

The first core work shows up in Git on September 9, 2026. PTY support, a session registry, and the daemon followed, alongside early work on one-line installation and upgrades. At first, adding an orchestration feature often meant going down a layer and building the Lua function it needed.

### A tree and an inbox

Starting over gave me a chance to revisit two assumptions. In Emacs, Butler and Steward were special roles. In Remuda, a session could start another session and become its lead. A member could lead a team of its own. The old arrangement still fit, and I could try others by changing who reported to whom.

I also gave each session an Inbox. A message could arrive, wait, and retain its sender and context while the session carried on with its terminal work. In the old setup I had mostly delivered messages by typing into the target terminal. With an Inbox I could come back later and see what had been asked. I had no idea how much would eventually depend on that distinction.

### Building the tool with the tool

For a while I did my day job in cc-butler and built Remuda alongside it. Terminal code kept me busy. On Windows, ConPTY could wait for a cursor-position response before producing more output. In another case the color disappeared at the screen-capture stage. I could work in Remuda by September 22, even though the display still glitched.

By the end of September I had three teams in Remuda working on Remuda itself. I’d run into something awkward, ask an agent to work on it, and try the result in the place where I’d found the problem. I still had to decide what was worth changing and check the result. Using the tool every day kept giving me concrete places to look.

### Who needs the strongest model?

I tried product owners, team leads, and members. I tried putting stronger models in lead roles, then tried a lighter model as lead with a stronger one available as an adviser. Routing a report and thinking through a difficult design can call for different kinds of attention. Sometimes the person closest to the problem, or the agent closest to it, has the most to contribute.

I could run those experiments in the session tree without changing Remuda’s code. They also made me wary of adding layers for their own sake. A lead can take work off Butler’s hands. A lead can also become another place where a decision waits.

### A read receipt only tells you so much

I’d hand off a task and come back to find that the agent had stopped, misunderstood the finish line, or reported to a lead who hadn’t picked up the next step. A reminder could prompt a session to check its original goal. A reply could attach an answer to the message that prompted it. A read receipt could show that the message had been fetched.

These were different kinds of evidence. A busy terminal could tell me the session was active. To know whether the work was moving, I still had to look at what had changed and compare it with what we’d set out to do.

## Across boundaries
{: #across-boundaries}

### A room I could visit from my phone

I wanted to ask for an update when I was away from my computer. I tried Matrix while I was still running cc-butler on two machines. I could bring both Butlers into the same room and talk with them from my phone.

Remuda already had an Inbox, so the Matrix bridge could carry messages between the messenger and the existing system. That got me through the door. As soon as I wanted to visit the worker directly or review a file it had made, I was back to looking for another way in.

### A migration I hadn’t planned

After an API key theft and a period of abnormal usage, we lost access to the Claude accounts we’d been using. I don’t know precisely how the account decisions were made. I do know that I needed to carry on, and Codex became my primary agent.

Some Butler commands I’d taken for granted were difficult to use from its sandbox. I exposed the operations through MCP and started looking at what each agent could tell me through its own interfaces. We could keep much of the work going because the code and many of the outputs were already in files and Git repositories. Later I used OpenCode alongside Claude Code and Codex. I wanted to be able to change agents and take my working environment with me.

### Three computers and one session list

Once the multiplexer could keep up, the agents themselves began to stretch the machine it ran on. I had computers I could put to work, so I started doing that over SSH. Soon I was hopping between machines to find the right session. It felt like the problem I’d had before I put a session list in Emacs.

I connected the Remuda instances into a cluster. By October 13 I could see sessions from three computers in one list. The work still ran on its own host, but I had somewhere to look for it without first remembering which machine I’d used.

### Where should the decisions live?

At first, one Butler per computer made sense. Once sessions could reach peers across the cluster, I could imagine a lead on one machine coordinating workers on two others. I could also keep teams local and let them work independently.

The machine owns the process and its terminal. The team describes who works together and who makes decisions. I’d never needed to separate those ideas while everything ran on a single laptop. The cluster made the difference visible.

### I went looking for a file

When an agent produced a document on another machine, I’d SSH into it to read the file. Remuda’s nodes were already connected, so I built a shared virtual file store on top of the cluster. It became Drive. An artifact could have a Remuda address I could use from another node.

Later, with several kinds of agents in use, I grew tired of installing the same guides in several places. I realized I already had somewhere to put the shared text and resources. Drive had grown out of a need to share outputs, and it could now also share instructions for how to work. It reminded me of Ward Cunningham’s wiki. Pages, links, and backlinks can do the job of a category system when you use them together.

## Learning to see the structure
{: #learning-to-see-the-structure}

### Other people were finding similar answers

When I saw Herdr and later tools such as Orca, I recognized pieces of the problem right away. I wondered whether I’d spent months building something somebody else had already made. I eventually tried Herdr. The resemblance was real, and I still found myself reaching for the tool that fit the way I’d come to work.

That was a useful encounter with an idea from Christopher Alexander’s *Notes on the Synthesis of Form*. How well a form works depends on its context. My context included several computers, different agents, documents I wanted to review, and the habit of altering the tools I used.

### What I wanted to do on a phone

I considered building a better Matrix client. Then I made a list of what I wanted to do. I wanted to visit a session, see its terminal if necessary, and open the HTML or image it had made. I already had sessions, a cluster, and Drive. The Remuda Browser brought them into the three-pane arrangement I’d used in Emacs.

On a phone I mostly wanted to ask what had happened or see a result. I kept the terminal for the times I needed commands and their output. For conversation, I wanted agents to compose a message with what they had found, what was still open, and what they needed from me. The Inbox gave that message somewhere to go.

### What the build times were telling me

While I was working on the Browser, I kept paying for builds of code that belonged to the daemon. I wanted to know how the two had become so entangled. I borrowed a technique from social network analysis and had agents draw the module dependencies, then cluster them into a dendrogram. I could see which modules already formed groups and which dependencies crossed the boundaries I expected.

Following the graphs alone got me part of the way. We also drew the architecture we wanted, then used the two pictures to decide where to make a small change. Neither picture could tell me whether a dependency was actually necessary. For that I had to go back to the code and the way the pieces were used.

### Getting an agent to look again

I’d used a similar approach in coaching. Describe what’s happening now, describe what you’re trying to make possible, and see what changes when you bring them together. I asked the agents to render their work, look at the result, and revise it. I did the same myself. After one change, the next useful boundary could be easier to see, and sometimes we redrew the target.

Alexander’s writing had made me curious about the relationship between beauty and function. A diagram could look orderly simply because of its layout. I wanted a picture that helped us ask better questions about the real structure, and a way to check the answers after we changed it.

## The unfolding
{: #the-unfolding}

### How chat came out of the Inbox

When I went to build chat, a lot of the behavior was already there. Messages had senders and recipients. Replies knew which message they answered. By showing those messages as a conversation, the Browser could let me chat with a session while keeping its terminal one tab away.

Group chat followed the same path. Mail can have multiple recipients and a reply can go to everyone. I could ask the agent doing the work a question with the lead in the room. The lead could hear the answer and carry on coordinating. A session tree was still useful for delegation. The conversation reached across its branches wherever the work called for it.

Alexander describes overlapping relationships like these in *A City Is Not a Tree*. I’d already built the session tree. I’d already built the Inbox. I needed both to see what was missing.

<figure class="product-figure journey-figure">
  <a href="assets/browser-release-chat.png"><img src="assets/browser-release-chat.png" alt="Remuda Browser with a session list, a chat thread, and a document preview side by side." width="2240" height="1300" loading="lazy"></a>
  <figcaption>The three-pane arrangement in Remuda Browser today, shown with the site’s sample release.</figcaption>
</figure>

### What was already there

I’ve read Christopher Alexander for years. In *The Nature of Order*, he writes about centers that strengthen one another, and possibilities within a place that can become clearer as it changes. While I was building Remuda, I began to recognize that experience.

The cluster let me reach other sessions and gave Drive a place to live. Drive put documents and shared skills within reach. Replies gave the Inbox threads, and the Browser brought those conversations and their documents onto the same screen. I’d made each piece for a particular reason. In combination, they made possible a way of working I couldn’t have described when I started.

I drew on social network analysis when the build got unwieldy. I drew on coaching when the agents needed to assess their own work. When a way of working kept proving useful, I could write it down as a skill and put it on Drive. One of those skills, Driver Relay, kept the overall goal with a navigator while another agent did one stretch of the work. After reviewing the result, the navigator could hand the next agent just the context it needed. I could ask for that by name once I’d written it down.

I’m the person developing Remuda, and coding agents wrote much of it with me. I still use it alongside other work, which gives me plenty of chances to find out where it falls short. As I write this, in December 2026, I’m finding out what happens when a worker, a lead, and I can talk in the same room. I expect something else will come into view as we use it.

That’s what I mean by *The Unfolding of Remuda*. I’ve been learning how software grows by making it, working in it, and paying attention to how it changes the way I work.

[Read the full 20-chapter account in Korean](https://wiki.wooridle.net/TheUnfoldingOfRemuda) · [See how Remuda works today](index.html#how-it-works)
{:.journey-end}
