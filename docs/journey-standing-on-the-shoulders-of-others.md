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

Jeongsoo Park · [Original in Korean](https://wiki.wooridle.net/TheUnfoldingOfRemuda)
{:.journey-byline}

- [01. I Felt I Was Wasting My Max Subscription](#chapter-01)
- [02. Why I Stayed in Emacs](#chapter-02)
- [03. Does It Matter Who Does the Typing?](#chapter-03)
- [04. Software That Kept Working After I Went Home](#chapter-04)

## 01. I Felt I Was Wasting My Max Subscription
{: #chapter-01}

*Standing on the shoulders of others*

I’ve been building and using a piece of software called Remuda.

It lets me run different kinds of coding agents on several computers, give them work, organize them into teams, talk with them, and look at what they produce.

Building it made quite an impression on me. I wanted to go back through the experience.

I hadn’t set out to build software like this. I had no plans to make a product and bring it to market. I started by using something somebody else had made.

### It can actually run things?

I think it was around February or March 2025 that I first heard about Claude Code.

People around me had told me several times that Claude was good. I hadn’t paid much attention.

Something about Claude Code caught my eye. It ran in the terminal.

It can actually run things?

There were already places where AI could write and execute code. The terminal, though, gives a developer access to just about everything they do. Read and write files, change code, build and test it, install programs, use Git, even connect to a server.

An AI could do the things a developer did in the terminal. Giving it a fixed set of features felt very different from letting it into the working environment itself.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/01-1.svg' | relative_url }}"><img src="{{ '/assets/journey/01-1.svg' | relative_url }}" width="904" height="248" alt="From writing code to running it and seeing the result" loading="lazy"></a>
  <figcaption>From writing code to running it and seeing the result</figcaption>
</figure>

I began using Claude Code around April 2025, before its general release.

### Get your money’s worth

I started using Claude Code fairly early, but it took me a while to get a Max subscription.

People said Max was much cheaper than paying for API usage. I put off deciding while I thought about how many accounts we would need and how much use we’d get out of them. I think we started using Max around September or October 2025.

We used one account per person. Since we were paying for it, I wanted us to make use of what we’d bought. Get your money’s worth. Use the whole thing.

At first I didn’t think I even needed an account. I spent a lot of time out of the office.

Once I got Max myself, I saw it differently. The subscription felt like a waste.

I’d open a Claude Code session and work with it. As soon as I switched to another task or stepped away, it sat idle too.

Would running several sessions make it feel more worthwhile? So I started opening more of them.

### From one to many

I’d give one session something to do and switch to another. I’d give that one a task too, then move to the next. Eventually I’d come back to the first to see how it was doing.

It would have been a mess if several sessions edited the same files at once. So I gave them separate directories with Git worktrees. Git already let you work in different directories from the same repository. There was no need to build that part myself.

At first I just wanted to use Claude Code more.

Then the work I was doing began to change.

With one session, I worked on one thing alongside it. With several, I had different jobs going at once. I’d check on each one and step in where I was needed.

Deciding where to put work and keeping track of it became part of my job. I didn’t call it agent orchestration at the time. I had no intention of building such a system. I just wanted a more convenient way to use several Claude Code sessions. A lot of Remuda’s features came about that way.

I wanted to use something more, so I did. And then I ran into problems my old way of working couldn’t handle.

All because I felt I was wasting my Max subscription.

## 02. Why I Stayed in Emacs
{: #chapter-02}

*Staying in a hackable environment*

When I started using several Claude Code sessions, I tried tmux. I split windows, made sessions, and moved among them.

After working that way for a while, a thought occurred to me.

Couldn’t I just do this in Emacs?

Emacs already let me open buffers, split windows, and move freely between them. Why did I need another tool?

### Someone had already made it

I looked around and found that somebody had already made it possible to use Claude Code inside Emacs.

What I needed was simple. Open a few terminal buffers in Emacs, start Claude Code in each one, and switch to the buffer I wanted.

What other people had made was enough. I took it and started using it.

I tried a few packages and settled on `claude-code-ide.el`. At first I used Emacs’s own buffer management, with no separate program for sessions.

I like how hackable Emacs is. That also gives me the freedom to start with what is already there. When it’s enough, it’s enough.

### A small feature I saw in cmux

While I was running those sessions, I came across a tool called cmux.

What caught my attention was the session list that stayed open at the side of the screen. It seemed like a small thing. If you spend your day moving between sessions, though, you can see the appeal.

In Emacs I could bring up a buffer list whenever I needed it. Having the list in front of me all the time was a different experience. I could see what was running without doing anything.

Oh, that’s nice.

I had little desire to move to cmux. Emacs was where I’d spent years making myself at home and finding ways to do more of my work in the same place. I could bring that one idea into the environment I already used.

I could make that in Emacs.

I thought about it for a month or two before I did anything. I had work to get on with, and my existing setup still worked.

Then one day I started building it.

I put the session list in its own panel. When I selected a session, Emacs took me there.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/02-1.svg' | relative_url }}"><img src="{{ '/assets/journey/02-1.svg' | relative_url }}" width="792" height="388" alt="The Emacs session list beside a Claude Code terminal" loading="lazy"></a>
  <figcaption>The Emacs session list beside a Claude Code terminal</figcaption>
</figure>

That was it.

The first version was code in my own Emacs configuration. I could change what I was using and try the change right away. I could even ask Claude Code to change the Emacs I was using to talk to it.

### Choosing what to make for myself

I hadn’t paid much attention to how much similar software was out there. Later I began to hear about agent management tools such as Orca. At some point it seemed like those tools were coming out all the time.

I could have tried each new one as it appeared. I thought I might get closer to what I needed by making it myself, without having to keep moving between tools.

Of course, making something myself is no guarantee it will be better.

I had started with tools made by other people too. Using them for a while was how I slowly found out what I needed.

### Moving from session to session

The panel turned out to be useful.

It was easier to move around, so I started working with ten or fifteen sessions open.

After a few days of that, I’d return to a session and ask, “What was phase five again?” I was the one who’d forgotten. The conversation where we’d decided the plan had already scrolled off the screen.

I remembered the document panel I’d seen in cmux. Could I pin the plan or GitHub issue beside the conversation? I built that in Emacs too. The document followed the session when I switched. When I asked Claude Code to open an issue, it could call an MCP tool to put it in that session’s panel.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-cc-v1-emacs-2026-06-30.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-cc-v1-emacs-2026-06-30.png" alt="My workspace on June 30, 2026. The session list is on the left, Claude Code is in the middle, and the GitHub issue for the current task is on the right." loading="lazy"></a>
  <figcaption>My workspace on June 30, 2026. The session list is on the left, Claude Code is in the middle, and the GitHub issue for the current task is on the right.</figcaption>
</figure>

Then I began to notice something I hadn’t seen clearly before. I was spending all day visiting sessions and typing. Here I’d give a session work. There I’d collect a report. Then I’d take one session’s result over to another.

It was easier to visit the sessions. I was still doing all the work that awaited me when I got there.

And then I thought, does it matter whether I do the typing or the AI does?

## 03. Does It Matter Who Does the Typing?
{: #chapter-03}

*The birth of Butler*

I had several Claude Code sessions open in Emacs. The session list made it easier to get from one to another. I still had to visit each one to give it work, check its results, and pass along anything it needed to know.

Then it occurred to me.

Could the AI do the typing for me?

### Permission to type in another buffer

Emacs already had the pieces I needed. It could start a terminal process, pass input to it, and display its output in a buffer. Sending input to a particular buffer was easy enough.

Could I give Claude Code access to that? I gave one Claude Code session an MCP tool that let it select another buffer and send it input. I named the session Butler.

I’d tell Butler about the work. Butler would talk to another session, and the session would report back when it was finished. I could stop going around to all the sessions myself.

Butler and the workers were all Claude Code. I’d given one of the existing sessions tools to list other sessions, read their output, and send them input. I also gave it a way to collect reports from the workers.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/03-1.svg' | relative_url }}"><img src="{{ '/assets/journey/03-1.svg' | relative_url }}" width="700" height="338" alt="The human, Butler, and workers in Emacs" loading="lazy"></a>
  <figcaption>The human, Butler, and workers in Emacs</figcaption>
</figure>

Once I’d made it, I barely used it at first. At my desk it was easier to select a session and speak to it directly. It was different when I was out. I could connect Claude Code’s remote control to just Butler and ask about all the other sessions.

One day Butler was reading the workers’ reports when it noticed that a change one of them had put into production might conflict with another worker’s task. It told them to stop and check. I hadn’t given it that specific instruction. The tools to read reports and speak to other sessions were already there, and Butler had put them together in a way I hadn’t expected.

<figure class="product-figure journey-figure">
  <a href="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-cc-v1-butler-2026-06-30.png"><img src="https://wiki.wooridle.net/TheUnfoldingOfRemuda?action=AttachFile&amp;do=get&amp;target=remuda-cc-v1-butler-2026-06-30.png" alt="On June 30, 2026, I shared the experience of using Butler with GoP." loading="lazy"></a>
  <figcaption>On June 30, 2026, I shared the experience of using Butler with GoP.</figcaption>
</figure>

### Delegating the creation of sessions

Then I saw something else.

Why was I the one creating the sessions?

When I started a new task, I made a working directory, started Claude Code in it, and explained the job. I did all of that myself.

Emacs could already work with the filesystem and start processes. I could give those abilities to Butler.

Now Butler could hand work to an existing session or start a new one when it needed to. The model stayed the same. Its working environment gave it more ways to act.

I think this was when I began to think seriously about agent orchestration.

### Butler got too busy

At first, I had all ten or fifteen sessions report to Butler. When I tried to talk to it, the answers took too long. Butler was busy talking to the other sessions.

I’d want to bring up some new work, but it was already occupied with reports and instructions for everything in progress. I’d made Butler for myself, and I could hardly get a word in.

So I made a role called Steward. Butler spoke to Steward, and Steward managed the other sessions. That separated what I wanted from Butler from the work of managing all the running tasks. It helped.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/03-2.svg' | relative_url }}"><img src="{{ '/assets/journey/03-2.svg' | relative_url }}" width="760" height="326" alt="Before and after adding a Steward" loading="lazy"></a>
  <figcaption>Before and after adding a Steward</figcaption>
</figure>

### Agents can have management bottlenecks too

I found it interesting to see problems I knew from human organizations turn up when I ran agents. How many people can one person look after? How much reporting can they keep up with? Where do management and decision-making belong?

People and AI agents work differently. In my setup, it still took time for an agent to talk to several members, understand their situations, and give them direction.

There was a real management bottleneck. I addressed it with two specific roles, Butler and Steward. At the time, that was sufficient.

These features lived in my Emacs configuration at first. I used the session list, document panel, Butler, and the workers there, then split them off into a separate package called cc-butler on July 3. I had never intended to start a standalone project.

When I went on to build Remuda, those experiences led me to make a different choice. I made room for different kinds of organizations instead of building Butler and Steward into the system as fixed roles.

## 04. Software That Kept Working After I Went Home
{: #chapter-04}

*When the editor became a server*

Using Butler changed the way I used Emacs.

I used to work in Emacs while I was at my computer. When I finished for the day, it had little to do. Now Butler and the other agents kept working after I went home.

Emacs stayed open and kept running. I could use it away from the office by connecting to my MacBook over SSH.

On July 15, I discovered that Butler had kept developing while I slept and had deployed to production by morning. I’d built it because I wanted it to work on its own, but seeing that sent a chill down my spine. Useful as it was, I had to pay attention to how far I was willing to let it go in my absence.

### Keeping it running

Once, my weekly usage allowance was shrinking fast even though I hadn’t assigned much work. I thought I should use Sonnet for some of the jobs I’d been giving Opus. Before changing models, I checked the sessions that were running. The ones that had been open a long time had built up enormous contexts. That seemed like the place to start. Coming up with a possible improvement was one thing. Finding out what needed fixing first was another.

As I ran cc-butler around the clock, I gradually built some supporting tools. Conversations grew long in every session, and compacting all that context manually became a job in itself.

I put the context size on Claude Code’s status line. Some Emacs Lisp checked it periodically and notified Steward when it passed a threshold. But did that mean it was time to compact? The agent might be in the middle of something. I had Steward decide when the time was right, then let code carry out the fixed steps.

I divided up the work between what needed judgment and what could run in a known sequence. I still had the weekly usage problem, but I had less to do by hand.

<figure class="product-figure journey-figure journey-diagram">
  <a href="{{ '/assets/journey/04-1.svg' | relative_url }}"><img src="{{ '/assets/journey/04-1.svg' | relative_url }}" width="1052" height="520" alt="Working hours before and after agents began running around the clock" loading="lazy"></a>
  <figcaption>Working hours before and after agents began running around the clock</figcaption>
</figure>

### What I found when I got to work

Working this way brought problems I hadn’t encountered before.

Sometimes I’d get to the office in the morning to find a macOS permission dialog. I hadn’t been at the console to answer it, and an agent’s work had stalled.

Emacs’s memory use kept growing. It had several terminal processes running, and it had to keep reading and processing the output from each process’s PTY. At some point it started to stumble. The PTY output needed to be drained continuously, and Emacs was falling behind. I couldn’t tell whether garbage collection was responsible or something else. Output backed up, and buffers started to misbehave.

Then the Emacs daemon crashed. At first I think it happened once every two or three weeks. As I ran more sessions, the crashes came closer together.

### I needed more sessions

I could have run fewer sessions to make it more stable. Someone else might have been able to live with that limit.

I was in a different position at the time. Developers were leaving after growing weary of the pressure around AI, and more work was falling to me.

I needed to get through more work, which meant running more agent sessions. The number Emacs could comfortably host was taking me in the opposite direction.

This isn’t going to work, I thought. I’ll have to build it again.

### What I was asking of Emacs had changed

Looking back, Emacs was still a good piece of software. I’d changed how I used it.

It had started as an interactive editor I worked in. Now it was an environment that needed to host several agent processes around the clock. It used to rest when I stepped away. Now that was when I needed it to keep working. My requirements had changed, and things I’d never had to worry about became problems.

That was why I decided to build a standalone program.

I still hadn’t set out to make a product for the market. I needed something that would let me keep working. And I wanted to carry the parts I liked about Emacs with me. In particular, I wanted an environment with a runtime built in, where I could keep adding the things I needed.

I wanted to move outside Emacs and take its philosophy with me.

- [Next · A new canvas](journey-a-new-canvas.html)
