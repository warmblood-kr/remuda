---
layout: site-doc
title: "Across boundaries"
description: "From Matrix and a switch to Codex to three machines, one session list, and a shared Drive."
article_class: journey
blog_order: 3
---

[Blog](blog.html) / The Unfolding of Remuda · Part 3 of 5
{:.journey-byline}

# Across boundaries

Jeongsoo Park · [Original in Korean](https://wiki.wooridle.net/TheUnfoldingOfRemuda)
{:.journey-byline}

- [10. Talking to Agents in a Messenger](#chapter-10)
- [11. A Migration I Hadn’t Planned](#chapter-11)
- [12. Three Computers as One](#chapter-12)
- [13. Where Should Intelligence Live?](#chapter-13)
- [14. I Set Out to Share Artifacts and Ended Up Sharing Skills](#chapter-14)

## 10. Talking to Agents in a Messenger
{: #chapter-10}

*Agents in a messenger*

As I ran more agents, I wanted an easier way to talk to them while I was out.

I’d seen people give agents work through messengers like Telegram or iMessage, and I liked the idea. I wanted to use something other than a commercial messenger. I already had a VPN at the office and used it for remote work. I wanted something that fit that setup.

### Choosing Matrix

I chose the Matrix messaging protocol.

I first used it while I was running two fleets in cc-butler. I invited the desktop Butler and the MacBook Butler to the same Matrix room, and the three of us could talk. Remuda didn’t exist yet. I took the experience with me when I built it.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-18-matrix.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-18-matrix.png" alt="September 9, 2026, GoP. This was when I was connecting the two cc-butler fleets through a messenger." loading="lazy"></a>
  <figcaption>September 9, 2026, GoP. This was when I was connecting the two cc-butler fleets through a messenger.</figcaption>
</figure>

To bring that connection over, I needed to connect it to Remuda’s Inbox.

I ran a Matrix homeserver and had Remuda instances join it. There were several sessions on each node, and Butler represented them with its own Matrix account.

I used Element as the Matrix client. I’d send something to Butler in the messenger, Butler would pass work to its child sessions, and it would send the result back.

### Connecting the messenger to the Inbox

The implementation was interesting too.

Check periodically to see if the account has new Matrix messages. If it does, turn them into internal messages and deliver them to the Inbox. When there’s a reply to one of those messages in the Inbox, turn it into a Matrix message and send it back out.

The Inbox was already there. I could connect the external and internal messaging systems and use the communication structure I had. The Matrix bridge is in the September 17 Git history.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/10-1.svg' | relative_url }}"><img src="{{ '/assets/journey/10-1.svg' | relative_url }}" width="700" height="444" alt="Connecting a Matrix room to Butler Inboxes" loading="lazy"></a>
  <figcaption>Connecting a Matrix room to Butler Inboxes</figcaption>
</figure>

### A room full of Butlers

For a while I found this very useful.

I could speak in a room with several Butlers. Each managed its own agents, kept work moving, and reported what came back. If one had made an image, it could send me the image. They could make files and send those too.

It was nice to run a group of agents without opening a terminal. The messenger made it easy to send files and click links. I could get in touch with Butler while I was on the move.

When I needed to check a session myself, I went back to the terminal. On October 13 I had three computers hooked up and still used Element most of the time. If auto review left something stopped, I’d go in and look. I called it going into the boiler room.

### The only people I could talk to were the Butlers

There was a catch.

It was nice to talk to the Butlers. They were also the only ones I could talk to. If I wanted to ask a child session a question directly, I still had to go through Butler.

That made my instructions feel less precise. Sometimes Butler took a long time to answer, or didn’t answer at all.

There’s also a difference between receiving a file an agent sends you and going to find the file you need yourself.

I had some trouble with Element too. Some things didn’t work properly on the iPad, and I couldn’t view HTML documents the way I wanted.

Those experiences helped lead to the Remuda GUI. I still liked being able to talk in a room with several Butlers.

I would bring that back later.

## 11. A Migration I Hadn’t Planned
{: #chapter-11}

*Beyond a single agent*

For a while I ran my agents mostly with Claude Code.

Then something unexpected happened. Our system was compromised and an LLM API key was stolen. There was a great deal of abnormal usage. The Claude accounts we used at the company were suspended, including the individual Max plans, team plans, and API platform accounts. Our appeal was rejected.

I don’t know the exact chain of events that led to the suspensions. We lost access to several accounts, and it became hard to reach our existing data. After that, accounts we opened with the company credit card kept being blocked within ten minutes.

The entire company had lost access to one of the world’s best AI systems.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-25-accounts.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-25-accounts.png" alt="November 3, 2026, GoP. What things looked like when the accounts were blocked." loading="lazy"></a>
  <figcaption>November 3, 2026, GoP. What things looked like when the accounts were blocked.</figcaption>
</figure>

I’d tried Codex before when I hit my weekly usage limit. This time I started using it as my main agent.

### Both are coding agents

When I started using Codex, I learned that things I’d built around Claude Code wouldn’t necessarily carry over.

Codex’s sandbox imposed tighter constraints. I’d exposed several Remuda and Butler features through the command line, and they were hard to use in the sandbox. I was uneasy about switching to a mode that lifted all the restrictions.

MCP was available, so I exposed those operations through MCP as well.

The developers’ code was in files and Git repositories. Most of the agents’ outputs were files too. We could start another coding agent, give it the same files, and get on with the work. It mattered that we could still start sessions, send messages, and receive reports.

### More information than I could read from a screen

When I mostly used Claude Code, I tried to tell what an agent was doing by reading the text in its terminal.

With Codex I came across interfaces such as app-server. That opened up other ways of finding out what an agent was doing.

I had to think about how I sent input too. Typing into a terminal could be unreliable. I built a path that used a socket.

I also improved how I used OSC signals to tell what title a session had and what it was doing.

### Depending on one agent

The unexpected migration was painful. It made me revisit things I’d built around one coding agent.

What I had made to work with Claude Code now had to work with Codex. Later I started using OpenCode too.

Each agent accepts input, describes its state, and exposes its capabilities a little differently. Remuda had to accommodate those differences.

If I changed agents, I wanted to keep the working environment I’d made. That experience also influenced how I thought about keeping skills and guides later.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/11-1.svg' | relative_url }}"><img src="{{ '/assets/journey/11-1.svg' | relative_url }}" width="1052" height="558" alt="Changing agents while keeping the working environment" loading="lazy"></a>
  <figcaption>Changing agents while keeping the working environment</figcaption>
</figure>

People on the office side had a harder time moving the artifacts, scheduled tasks, and Cowork sessions they’d set up in the service. Changing a model and starting your work all over again are two different things. I wanted to keep using good models and keep my work somewhere I could take it with me.

I couldn’t have chosen the circumstances. They pushed Remuda toward being able to work with different kinds of agents.

## 12. Three Computers as One
{: #chapter-12}

*Beyond a single machine*

Moving from Emacs to Remuda let me run more agent sessions.

This time it was the computer itself that began to get in the way.

### Once the multiplexer could keep up

Claude Code sessions used quite a bit of memory. With several open, it added up.

They would sometimes compile things at the same time. Remuda was written in Rust, so when several agents working on Remuda ran builds, the CPU load climbed too. The MacBook started to stutter.

A program I barely thought about when I ran one copy was a different matter when ten or twenty copies were all building and testing. I started closing Electron apps I wasn’t using to save memory. Giving work to one more agent had become easy. Finding more CPU, memory, and storage was harder.

In Emacs I ran into the editor’s limits before I could run that many sessions. Once I eased that bottleneck, the agents and builds started to hit the machine’s limits.

### Idle computers

Some developers had left, and there were computers going unused.

I ought to use that one too.

So I put a second computer to work. One was in front of me. I used SSH to reach the other. When I worked from home, I connected to both over SSH.

Two were manageable. There was another MacBook sitting idle. I’d have liked to use it too.

I didn’t trust myself to keep up with all those sessions inside three separate SSH connections.

I had the computing power. I could use it to run more agents. The trouble was the interface I had for managing them.

### Back to the session list

It was much like going from one Claude Code session to several.

Once there were several sessions, I needed a session list. Now there were several computers.

Could I just show the computers in the session list? I could put each computer’s sessions below it and let the user pick one there.

To do that, the copies of Remuda on those machines had to talk to each other. I needed to find out which sessions were on which nodes, send input to a remote session, and bring its output back.

I began connecting Remuda instances into a cluster. Node identities and registration, and reading a remote session tree, show up in the Git history on September 29.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/12-1.svg' | relative_url }}"><img src="{{ '/assets/journey/12-1.svg' | relative_url }}" width="980" height="500" alt="Managing sessions on three nodes through one interface" loading="lazy"></a>
  <figcaption>Managing sessions on three nodes through one interface</figcaption>
</figure>

I wanted to use the nodes as one logical pool. I borrowed the way kubeadm bootstraps a cluster when I designed how a node would join. Sessions and their relationships had already existed on one node. I wanted to be able to work with those on another node in the same way.

### Working without thinking about which computer

Once that worked, I could manage three computers through the same Remuda interface. I could visit the session I wanted without connecting to one computer and then another.

Each session still ran on a particular computer. It used that host’s CPU and memory and could access its filesystem. From where I was managing the sessions, I could treat them as one environment.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-24-oct13.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-24-oct13.png" alt="October 13, 2026, GoP. The nodes and the sessions on each node are on the left." loading="lazy"></a>
  <figcaption>October 13, 2026, GoP. The nodes and the sessions on each node are on the left.</figcaption>
</figure>

I still spent most of my time in Element. When a session stopped for auto review, I sometimes needed to go into the terminal. Most of the time I talked to Butler. When I needed to, I looked underneath to see what was actually happening.

I extended the Inbox to work across the cluster. A session on one node could send a message to another node’s session and get a reply.

The cluster gave the agents on different computers a way to work together. It also gave me a way to see the terminals on those computers.

I’d started with some idle computers I wanted to put to use. Once there was a cluster, I had questions I’d never needed to think about before.

One of them was where intelligence should live.

## 13. Where Should Intelligence Live?
{: #chapter-13}

When I first made Remuda, the computer was the natural boundary of the system. The Remuda daemon lived on that computer. The Lua runtime lived in the daemon. Butler’s functions ran on top of that.

Once I put several computers in a cluster, I had an interesting question. Should the runtime stay within each node? Could it run at the level of the cluster?

### Does every node need a Butler?

It felt natural to give each node its own Butler. Installing the existing system on several machines gave you that arrangement. The Butler on each node managed the sessions under it.

In cc-butler, the desktop Butler gave work to the desktop’s workers and the MacBook Butler gave work to the MacBook’s. The two Butlers and I shared a Matrix room. Each computer was one fleet.

Now it was possible to send messages to sessions on other nodes and visit those sessions. Did each node still need its own layer of intelligence? I could also imagine something that made decisions for the whole cluster.

### Physical and logical boundaries

Before the cluster I had never had to ask. A computer was the system.

Once there was a cluster, I could see that the boundary around the computing resources and the boundary around an agent organization could be in different places.

Do the members of a team have to be on the same computer? Do the agents a PO manages have to run on the same node as the PO?

They might not have to.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/13-1.svg' | relative_url }}"><img src="{{ '/assets/journey/13-1.svg' | relative_url }}" width="816" height="580" alt="Two ways to place intelligence across a cluster" loading="lazy"></a>
  <figcaption>Two ways to place intelligence across a cluster</figcaption>
</figure>

A computer is where an agent runs. An organization describes the relationships the agents work in.

In the session tree, a lead has members below it and a member can have members of its own. In the cluster, I could place a lead on the first computer and put the workers on the second and third. I could also give each computer a team and a Butler. I could connect the same computers and get a different organization out of them.

There was also the question of where to run the runtime that provided Butler’s functions.

Input reaches a session’s terminal on the computer where it runs. The judgment about which session to give the work to can happen elsewhere. Making that decision might even depend on knowing what sessions are on the other nodes.

When those things all happened in one machine, I had little reason to think about them separately.

### A new layer brings new questions

There are trade-offs to coordinating everything centrally and giving each node some independence.

Something overseeing the whole system could make it easier to distribute work across nodes. A node with its own intelligence might be able to carry on if the central component went down.

I could choose a mixture. Some functions could run on each node, with others working at the level of the cluster.

Those were interesting questions to sit with at the time.

I’d connected several machines because I needed more computers. Now I was thinking about where to put intelligence. The new structure had opened up a design space that hadn’t existed before.

I kept having that experience as I built Remuda.

## 14. I Set Out to Share Artifacts and Ended Up Sharing Skills
{: #chapter-14}

*One structure, many purposes*

It was easier to manage sessions once I’d connected the computers in a cluster.

It was still awkward to see the files the sessions made.

An agent would report that it had made a document and give me the path. I was looking at its session through Remuda. The file was on the computer where that session was running.

### All to see one file

At first I used SSH to connect to the computer. Sometimes I opened the file in Emacs.

By then I was doing most of my work in Remuda. Getting Emacs out and connecting over SSH to see one file felt like a lot. I could visit the session. I still had trouble visiting the file.

I think I need something like a shared drive.

I wanted a virtual filesystem the whole cluster could use, independent of the local filesystem of a particular computer.

I thought about it and realized the Remuda instances were already connected. Could I put the filesystem on top of those connections? I made a cluster-wide VFS. It’s called Drive now. On October 18 the Git history shows a virtual file store for the cluster, replicas, and `remuda://` URIs.

I had a way to treat a file’s physical location separately from how I reached it.

### Do I have to install each one by hand?

I was also using several kinds of coding agents on several computers. Managing skills was becoming a job of its own.

Claude Code, Codex, and OpenCode each have their own ways of discovering, installing, and using skills. I had several computers on top of that.

A skill or plugin marketplace can be a good feature for an agent. If you mostly use that agent, it can be convenient.

If you use several agents together as I do, or have to move to a different agent, you face a different problem. Do I have to install every skill I use? If I edit one, do I have to update every environment?

In November I was using three laptops and a desktop. I could install a new skill in one place and still have more to do. Skills kept changing too. I was working the same way everywhere, but I kept adding places to install and update what I used.

### Drive as a skill store

Then I remembered I already had Drive.

I’d made it as a place to share the things agents produced. At heart a skill is a guide an agent can read and use when it needs it. Some have scripts or other resources, and each agent discovers them in its own way. Surely I could at least give the guides and resources one place to live?

I could use Drive as a skill store. The Butler history from October 18, when VFS was implemented, already shows support for reading guidance in the cluster’s file store.

Using it was simple. I listed the files with `remuda vfs ls` and put a Markdown skill file on Drive with `remuda vfs put <file>`. Other nodes could use it. When I made a pattern called Driver Relay, I could ask an agent to apply the pattern in VFS. It could read the file and do much the same thing as it would with a skill.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-nov11.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-nov11.png" alt="November 11, 2026, GoP. Sharing skills across nodes." loading="lazy"></a>
  <figcaption>November 11, 2026, GoP. Sharing skills across nodes.</figcaption>
</figure>

Discovery and tool execution still worked differently in different agents. Many of my skills were text about how to work. Being able to read that text in several places handled much of what I needed. Making a new skill and distributing it to several agents became almost the same act.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/14-1.svg' | relative_url }}"><img src="{{ '/assets/journey/14-1.svg' | relative_url }}" width="680" height="412" alt="How Drive grew from sharing artifacts to sharing skills" loading="lazy"></a>
  <figcaption>How Drive grew from sharing artifacts to sharing skills</figcaption>
</figure>

### Ward Cunningham’s wiki

I like designing this way.

Ward Cunningham’s wiki is a good example. Suppose you want categories in a wiki. You could make a category data structure and build a separate way to assign a page to a category. But the wiki already has pages and links. Put a link to the category page at the end of each page, then look at the category page’s backlinks. There are the pages in your category.

You can make a feature called categories out of features you already have.

I like the philosophy of making a core that runs through several different uses.

Ward Cunningham was strongly influenced by Christopher Alexander. The design I liked in the wiki and Alexander’s philosophy were related. I felt I’d had a similar experience when I found that the drive for sharing artifacts could hold our skills too.

Sometimes the possibility of a new feature is already there in the structures you’ve made.

- [Previous · A new canvas](journey-a-new-canvas.html)
- [Next · Learning to see the structure](journey-learning-to-see-the-structure.html)
