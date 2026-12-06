Feature: Find and return to a conversation
  Operators can find work through a session, recent threads, or Drive.

  Scenario: Two paths open the same thread
    Given an operator can read a session's thread
    When the operator opens the thread from Threads and starts a reply
    And views the same thread in the session's Conversation
    Then the same thread and reply draft are visible
    And the session's terminal is detached
    When the operator goes back
    Then the session's Conversation list is visible

  Scenario: A document returns to its source
    Given a thread was opened from the Unread list in Threads
    When the operator opens an attachment and goes back
    Then the same thread and draft are visible
    When the operator goes back again
    Then Threads shows the Unread filter at its previous scroll position
    And focus falls on the nearest remaining item when the original row is now read

  Scenario: A document opened from Drive returns to Drive
    Given a file in Drive can also be opened as a conversation attachment
    When the operator opens the file from Drive and goes back
    Then the Drive tree and its position are restored

  Scenario: The Android Back action handles the nearest dismissible surface
    Given the operator has opened a thread and the software keyboard is visible
    When the operator uses system Back
    Then the keyboard closes and the thread stays visible
    When the operator opens the navigation drawer and uses system Back
    Then the drawer closes and the thread stays visible
    When the operator uses system Back again
    Then the originating thread list is visible
