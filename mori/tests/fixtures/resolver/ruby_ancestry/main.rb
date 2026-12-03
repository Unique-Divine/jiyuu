module Greetable
  def greet
    'hello'
  end
end

module Audited
  def save
    'audited'
  end
end

module Findable
  def locate
    'found'
  end
end

class Base
  def greet
    'base'
  end
  def helper
    1
  end
end

class Child < Base
  include Greetable
  prepend Audited
  extend Findable

  def save
    'child'
  end

  def probe
    self.helper
    self.greet
    self.save
  end
end

class CycleA < CycleB
  def run
    self.present
    self.absent
  end
end

class CycleB < CycleA
  def present
    1
  end
end

def probe_class
  Child.locate
end
