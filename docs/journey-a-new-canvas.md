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

Jeongsoo Park · [Original in Korean](https://wiki.wooridle.net/TheUnfoldingOfRemuda)
{:.journey-byline}

- [05. Out of Emacs, With Its Philosophy Intact](#chapter-05)
- [06. When I Got the Chance to Start Again](#chapter-06)
- [07. Building the Tool With the Tool](#chapter-07)
- [08. Experiments in Organizing Work and Intelligence](#chapter-08)
- [09. Giving Someone a Job Doesn’t Mean It Gets Done](#chapter-09)

## 05. Out of Emacs, With Its Philosophy Intact
{: #chapter-05}

*Building a hackable foundation*

The crashes made me think I should build a standalone program.

Once I started thinking about building it, other questions came up. What language should I use? How would people install it? How would I distribute it? How could people extend it?

### What if it took one line to install?

Anyone who wanted to use the Emacs-based cc-butler first had to install Emacs, set up a package manager, and install the necessary Emacs Lisp packages.

That might be easy enough for someone already using Emacs. I wanted something simpler.

Wouldn’t it be nice to download it with one command and run it right away? That was one reason I chose Rust.

Looking back at the early Git history, I can see one-line installation and upgrades, along with two release channels, on the day after development began.

I thought about installation and distribution early. It was the stability problem that got me out of Emacs. Ease of installation helped me decide what platform to build on next.

At first I wanted to use something already built and working well, like tmux or Zellij. I wanted a live image environment where I could change the program from inside the running system and immediately use the changes. My understanding at the time was that Zellij’s WASM plugins worked differently from having a language runtime inside the application that could change the environment as it ran.

### Which runtime to embed?

I wanted the new program to have a runtime of its own.

I thought about a Lisp first. I considered Guile, GNU’s implementation of Scheme. There was a lot to weigh up about embedding it in a Rust program the way I wanted. JavaScript was another possibility. Somehow I could never bring myself to pick it.

I chose Lua. It was old, mature, and had been embedded in all kinds of programs.

I wanted to provide basic operations and build up new features on top of them. Otherwise I would have had to keep hard-coding features into the terminal multiplexer.

Just as Emacs Lisp can call primitive functions implemented in C, I wanted Lua to be able to call primitives implemented in Rust.

I also considered that, if I made up my own Lisp dialect, the language models might know little about its syntax or libraries. I needed a language I could embed and actually use to build features.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-19-lua.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-19-lua.png" alt="Notes from September 22, 2026, and a look at Remuda on September 29." loading="lazy"></a>
  <figcaption>Notes from September 22, 2026, and a look at Remuda on September 29.</figcaption>
</figure>

### First, something like tmux

Before I could put Butler on top, the terminal multiplexer had to work. I needed to start processes, handle input and output through a PTY, manage sessions, and attach to them.

The first implementation of the core shows up on the night of September 9, 2026. It included an interface for agent processes, a way to inject time, and atomic writes. The next day brought a working PTY implementation, a session registry, a daemon, a session list, and the ability to attach.

Then I embedded the Lua runtime and bound the primitive functions. I made the Remuda manager’s functions available through MCP from inside a session.

Now an agent could use those functions just as a person could.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/05-1.svg' | relative_url }}"><img src="{{ '/assets/journey/05-1.svg' | relative_url }}" width="520" height="432" alt="From the Rust core to the Butler application" loading="lazy"></a>
  <figcaption>From the Rust core to the Butler application</figcaption>
</figure>

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-diagram-5.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-diagram-5.png" alt="An early diagram of Remuda’s layers. Rust provided terminal and session primitives, Lua exposed the runtime and its functions, and Butler used them to coordinate sessions." loading="lazy"></a>
  <figcaption>An early diagram of Remuda’s layers. Rust provided terminal and session primitives, Lua exposed the runtime and its functions, and Butler used them to coordinate sessions.</figcaption>
</figure>

### Building from the bottom up

In the beginning, every time I wanted a feature, I’d find that the primitive it needed didn’t exist yet. I had to make it first. The Lua libraries were still thin too.

As the primitives and libraries accumulated, I could work faster. Each feature gave me something I could use to build the next.

Buffers and windows show up in the September 13 history. That was when I moved the session list into a buffer.

Concepts I’d used in Emacs were appearing again in this new environment. I like working this way. Make some basic pieces and put them together into structures that do more.

There’s a lot to do at first. Once you’ve laid enough of the foundation, the work you’ve done makes the next job easier. Eventually I’d think of a feature and discover that everything I needed was already there. Those moments were especially fun.

## 06. When I Got the Chance to Start Again
{: #chapter-06}

*A new canvas*

When I moved cc-butler over to Remuda, I made two things differently.

The tree and the Inbox.

### Keeping the roles open

In cc-butler, all the sessions were under Butler. When Butler got too busy, I added the role of Steward.

Should Butler and Steward be fixed roles in Remuda too? I decided that they could be ordinary sessions.

Any session could create a child session and manage it. The child could then become a lead itself.

That was the tree. I could still make the old arrangement with Butler and Steward. I could make other arrangements too.

Starting a session created a leader–member relationship between its creator and the new session. The member could become the lead of its own sessions. Steward’s work was still needed. I could give it to an ordinary session.

### Sending to an inbox

The second thing was the Inbox.

In the old setup, I often delivered a message by typing into the other session.

In Remuda, each session had its own Inbox. When another session sent a message, it arrived there. The recipient got a notice and could then read the message in its Inbox. Delivery and terminal input became separate operations. The Inbox alone was part of what made me want to move to the new system.

If I’d built exactly what I already had, I might have stayed with the familiar setup. I wanted to find something the old system hadn’t let me do.

I’d experimented with sending messages through files in cc-butler. In Remuda I wanted a record I could look at later to see who had asked whom to do what. Claude Code and Codex could also send messages to each other. The fact that they were different programs didn’t have to get in the way.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-20-tree-mail.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-20-tree-mail.png" alt="Remuda as I shared it with GoP on September 29, 2026. A multi-level session tree and mail inbox." loading="lazy"></a>
  <figcaption>Remuda as I shared it with GoP on September 29, 2026. A multi-level session tree and mail inbox.</figcaption>
</figure>

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/06-1.svg' | relative_url }}"><img src="{{ '/assets/journey/06-1.svg' | relative_url }}" width="738" height="306" alt="How cc-butler and Remuda handle roles and input" loading="lazy"></a>
  <figcaption>How cc-butler and Remuda handle roles and input</figcaption>
</figure>

### The value of a fresh canvas

I think it’s important to use the system you already have and make it better.

Every now and then, though, you get a fresh canvas. You might be building software for a new customer, starting a project at work, or taking one feature from an existing system and building it in another service.

You get to bring what you learned with you and start a little differently. You can revisit assumptions that were hard to change while you were using the old system.

### The second-system effect

There’s also Fred Brooks’s second-system effect.

It’s easy to cram the things you couldn’t fit into the first system into the second and end up with something too complicated. Building a new system carries that risk. I spent a lot of the early days fixing a garbled terminal display or output that hadn’t been processed properly. I had to solve problems the old system had already solved.

There’s still value in getting the chance to start again.

A system that works is worth using. When an opportunity to build something new does come up, there’s a chance to act on what the last system taught you.

The tree and the Inbox were two chances I took in Remuda.

I didn’t know where they would lead. Looking back, those two choices gave many later features a place to start.

## 07. Building the Tool With the Tool
{: #chapter-07}

I kept cc-butler when I started building Remuda. I had actual work to do.

I did the work in the old system while I built the new one. For a while I’d given myself an extra job.

### Terminals were more complicated than I thought

The first Remuda had the basics of a terminal multiplexer.

There was still a long way to go before I could replace cc-butler. I had to embed the Lua runtime, make the primitives, and move cc-butler’s features over one at a time.

Once I tried running real agents in it, I ran into all kinds of problems.

I spent a lot of time early on chasing terminal I/O glitches. The display could break, the output could fail to refresh, or input could reach the program in a way I hadn’t expected. Displaying a terminal means keeping track of cursor position, screen size, colors, control sequences, screen updates, and input processing as well as reading the process’s output.

Some of that is still in the early Git history. On Windows, ConPTY could stop producing output while it waited for a cursor-position response. In another case colors disappeared. After tracing it for a while, I found they were fine until the screen was captured.

I had to deal with those problems one by one.

By September 22 I could do real work in Remuda. It had been about twelve days since I created the license file. The screen could still get garbled, and output could still be late. I could work in it by then, with the glitches still there.

### Between two systems

Having the old system meant I could keep working while the new one was immature. I could move over when the new system could handle enough of the work.

Maintaining both took time. It suited my situation better than throwing out the one that worked and waiting for the new one to be finished.

I moved to Remuda a little at a time.

### The thing I was making and the thing I made it with

Once Remuda was far enough along to run Butler, I started developing Remuda inside Remuda.

It was the software I was developing. It was also the software I used to develop other products. Then it became the software I used to develop itself.

I found that relationship interesting.

I’d use Remuda and find something awkward. In Remuda, I’d give agents the job of fixing it. When the feature was ready, I’d start using it. Then I’d find something else.

By the end of September I had three Remuda development teams under Butler. Butler spoke to three lead sessions, and each lead spoke to the four or five sessions below it and to Butler above it. The organization developing Remuda consisted of Remuda sessions.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/07-1.svg' | relative_url }}"><img src="{{ '/assets/journey/07-1.svg' | relative_url }}" width="740" height="388" alt="Using Remuda to build Remuda" loading="lazy"></a>
  <figcaption>Using Remuda to build Remuda</figcaption>
</figure>

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-21-sept29.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-v1-21-sept29.png" alt="I shared the story of the three teams with GoP on September 29, 2026." loading="lazy"></a>
  <figcaption>I shared the story of the three teams with GoP on September 29, 2026.</figcaption>
</figure>

### Making what I need

Remuda is only part of my work. I had other products to develop and operate at the company.

At times it felt like a lot to spend time making Remuda too. But improvements to it helped me with those other jobs. Changing the tool improved the work I used it for, including developing Remuda itself.

It still took me to decide what to improve, work out a design, and check the results. Even so, making a tool that I could then use to make itself better was a fascinating experience.

I found the requirements by using the tool. The tool grew as I worked on those requirements. As I began using what I’d built, the way I worked grew and changed too.

## 08. Experiments in Organizing Work and Intelligence
{: #chapter-08}

*The architecture of intelligence*

When I made Remuda, I arranged sessions in a tree. With that in place, I could try different kinds of organizations.

### Reducing the span of management

First I could make the familiar setup with Butler, Steward, and workers.

Then I wondered what would happen if one Steward had fewer workers to manage. I made several Stewards and gave each a few workers. They were team leads of a sort.

I could do that by rearranging sessions in the tree, with the same code underneath.

We were developing several products and services at the company at the time. I wondered if it would make sense to organize around products instead of putting all the leads under Butler. So I added the role of product owner, or PO. I put several POs below Butler, team leads below each PO, and the members doing the work below each lead.

I tried several arrangements with different numbers of levels.

In the setup I was using in late September, Butler had three Remuda team leads and each lead had four or five workers. Butler talked to the three leads and they looked after their workers.

It took a prompt such as “Make a team under you.” I didn’t have to change Remuda’s code.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/08-1.svg' | relative_url }}"><img src="{{ '/assets/journey/08-1.svg' | relative_url }}" width="760" height="454" alt="Choosing organizational hierarchy and model capability independently" loading="lazy"></a>
  <figcaption>Choosing organizational hierarchy and model capability independently</figcaption>
</figure>

### Should the lead be the smartest one?

Next I had to decide how capable a model to put in each role.

I tried a more powerful model as lead and lighter models as members. A lead has to understand a job, break it down, give it to other agents, and evaluate what comes back.

I also tried a lighter model as lead and put a stronger one in the role of adviser or designer.

I was separating management from deep thinking. A lead spends part of the day checking messages, finding out where things stand, and getting tasks to the right sessions. A deep analysis of a problem, an assessment of a design, or the invention of a new approach might need a stronger model. Why should that model have to sit at the top of the organization?

I could try that with a prompt like “Start the adviser with Opus 5.5.” It let me try very different arrangements without changing code.

### Intelligence and authority

Those experiments taught me to think about intelligence and authority separately.

A session that manages other sessions doesn’t need the strongest model for every subject. A member can understand a particular problem more deeply than the lead. A separate adviser can be a better choice for a design decision.

The lead can ask for those judgments and make use of them.

Which combination works best will depend on the task and the models. I had tried some combinations and was still learning from them.

### A place to try different organizations

Looking back, I’d made an environment for trying different organization charts.

Reorganizing people is hard. With agents it can be comparatively cheap to change the arrangement and see what happens.

A plausible organization chart can still get you late reports, instructions that don’t reach the recipient, and a middle manager who becomes a bottleneck. Another level can mean another place where a message has to be passed along.

This was an experiment I could keep running.

It started as a way to keep Butler from getting overwhelmed. It became a way to try different arrangements of an organization and the intelligence available to it.

## 09. Giving Someone a Job Doesn’t Mean It Gets Done
{: #chapter-09}

*The problem of continuity*

I’d give an agent a task and come back to find it unfinished.

Some agents had stopped partway through. Some thought they were done at a point that looked different from the finish line I had in mind. Some seemed to have forgotten what they’d previously agreed to do.

As I ran more agents, these problems started to matter more.

### Waking a session up periodically

I made a scheduler. Like cron, it could come by and wake a session on a schedule.

The September 13 Git history shows support for running schedules registered through Lua. A stopped agent would have a chance to look at its situation again at a particular time.

It might wake up and still have no idea what to do. It might already be finished and have no reason to wake up. It did give me another option besides visiting every session myself to find out whether it was still working.

I’d had this problem in cc-butler too. In the course of solving one difficulty after another, Butler and I could both lose sight of what we’d originally set out to accomplish. In August I thought up something called North Star. Give each topic a clear definition of done, put its goal in a North Stars Org file, and return to it periodically.

The question was simple. I know we ran into problems along the way. Did we finish the thing we set out to do? I didn’t want to rely on Butler remembering to ask. Forgetting the goal was the very problem I was trying to solve. A deterministic timer in Emacs could choose when to ask, and Butler could think about what to do if the goal was still open. Waking a session up and bringing it back to its purpose were two different jobs.

### Sending and sending again

Another problem appeared when I used the Inbox.

One session asked another a question. The second sent an answer. Then came another question. The messages were related, although each arrived as a new message.

I wanted to tie them together around a topic.

I added replies. Sending a new message and replying to an old one became different operations. A reply records a relationship to another message, and you can follow those relationships to assemble a thread.

At the time I wanted to manage the messages between agents more easily. I wasn’t thinking about a chat mode when I implemented replies.

Mail also gave me forwarding. I could keep a record of who asked whom for something and which message had been answered.

### Reading and working

A lead would say it had handed a task to a member. The member might still have done nothing.

Had the message gone missing? Had it arrived unread? Had it been read without the work starting? It was hard to tell. So I added a notice when a message reached an Inbox and a receipt for the sender when it was read. I could at least find out whether it had been read.

Reading a message and doing the work are different things.

At first I tried asking agents to report that they’d read a message. They forgot to do that too. I attached the receipt to the act of reading itself. It cut down on messages just to ask whether a message had been seen.

Later, signals such as OSC sequences let me tell more about a session’s activity. I could see more clearly whether it was working or idle and what task title it showed.

Activity is its own kind of evidence too. A session using CPU and printing to the terminal might still be getting no closer to the goal.

### A report is another step

Sometimes a member finished a task and reported it to the lead, and the lead never picked up the next job.

Finishing one task is different from finishing the work as a whole. Someone needs to check the result, decide what comes next, and hand off that work where necessary. Distributing tasks was only the beginning of orchestrating agents.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/09-1.svg' | relative_url }}"><img src="{{ '/assets/journey/09-1.svg' | relative_url }}" width="1052" height="410" alt="Six checks that keep work moving" loading="lazy"></a>
  <figcaption>Six checks that keep work moving</figcaption>
</figure>

I needed to tell whether a message had been sent and read, whether the work had started, whether it was actually moving forward, and whether someone had checked the result.

I also wanted the work to keep moving through each of those steps. One thing I’m interested in is how long agents can keep a piece of work going. The other is whether the result is any good when they do.

I’m still thinking about both.

- [Previous · Standing on the shoulders of others](journey-standing-on-the-shoulders-of-others.html)
- [Next · Across boundaries](journey-across-boundaries.html)
